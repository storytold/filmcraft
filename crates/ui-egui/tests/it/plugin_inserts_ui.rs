//! Audio plug-ins in the UI: the Audio Track Mixer's insert menu, the Track Fx Editor on a plug-in
//! insert, the Parameters section of Effect Controls and the plug-in's own editor window. A
//! stand-in host offers one plug-in, only while [`Listed`] is held (the host slot and the scanned
//! list are process-wide, so the tests here take turns).

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use filmcraft_project::EffectInstance;
use filmcraft_project::plugin::{PluginDescriptor, PluginFormat, PluginParam, PluginParamKind};
use filmcraft_render::plugins::{EditorEvents, EditorWindow, PluginHost, PluginInstance, ScanReport};
use serde_json::{Value, json};

use crate::support::{Drive, driver, painted_texts};

driver!(Driver);

static LISTED: AtomicBool = AtomicBool::new(false);
static HAS_EDITOR: AtomicBool = AtomicBool::new(true);
/// Every editor window the stand-in host opened, newest last.
static EDITORS: Mutex<Vec<Arc<Opened>>> = Mutex::new(Vec::new());
static TURN: Mutex<()> = Mutex::new(());

/// What one stand-in editor window was asked, and its events to speak as the plug-in.
struct Opened {
    title: String,
    values: Vec<f64>,
    events: Arc<dyn EditorEvents>,
    sets: Mutex<Vec<(usize, f64)>>,
    raised: AtomicUsize,
    dropped: AtomicBool,
}

struct Window(Arc<Opened>);

impl EditorWindow for Window {
    fn set_param(&mut self, index: usize, value: f64) {
        self.0.sets.lock().unwrap().push((index, value));
    }
    fn is_open(&self) -> bool {
        true
    }
    fn raise(&mut self) {
        self.0.raised.fetch_add(1, Ordering::SeqCst);
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        self.0.dropped.store(true, Ordering::SeqCst);
    }
}

struct StandIn;

struct Silent;

impl PluginInstance for Silent {
    fn set_param(&mut self, _: usize, _: f64) {}
    fn process(&mut self, _: &mut [&mut [f32]]) {}
    fn reset(&mut self) {}
}

impl PluginHost for StandIn {
    fn formats(&self) -> Vec<PluginFormat> {
        if LISTED.load(Ordering::SeqCst) { vec![PluginFormat::Clap] } else { Vec::new() }
    }
    fn default_folders(&self) -> Vec<(PluginFormat, std::path::PathBuf)> {
        Vec::new()
    }
    fn scan(&self, _: &[(PluginFormat, std::path::PathBuf)]) -> ScanReport {
        ScanReport::default()
    }
    fn instantiate(&self, _: &PluginDescriptor, _: f32, _: usize, _: usize, _: bool) -> Result<Box<dyn PluginInstance>, String> {
        Ok(Box::new(Silent))
    }
    fn has_editor(&self, _: &PluginDescriptor) -> bool {
        HAS_EDITOR.load(Ordering::SeqCst)
    }
    fn open_editor(&self, _: &PluginDescriptor, title: &str, values: &[f64], events: Arc<dyn EditorEvents>) -> Result<Box<dyn EditorWindow>, String> {
        let opened = Arc::new(Opened {
            title: title.into(),
            values: values.to_vec(),
            events,
            sets: Mutex::default(),
            raised: AtomicUsize::new(0),
            dropped: AtomicBool::new(false),
        });
        EDITORS.lock().unwrap().push(opened.clone());
        Ok(Box::new(Window(opened)))
    }
}

/// The one plug-in, listed until dropped. Its own name, its parameter's and its choice are
/// "Shape", which the Italian catalog translates. Its second parameter is a number the plug-in
/// shows as -60 to 0 (from 0 to 1 in its own units), its third a switch.
struct Listed {
    id: String,
    _turn: MutexGuard<'static, ()>,
}

impl Listed {
    fn new() -> Self {
        let turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
        HAS_EDITOR.store(true, Ordering::SeqCst);
        EDITORS.lock().unwrap().clear();
        let plugin = PluginDescriptor {
            format: PluginFormat::Clap,
            uid: "test.ui-inserts".into(),
            name: "Shape".into(),
            vendor: String::new(),
            version: String::new(),
            path: "/nonexistent/ui-inserts.clap".into(),
            params: vec![
                PluginParam {
                    id: "0".into(),
                    name: "Shape".into(),
                    min: 0.0,
                    max: 1.0,
                    default: 0.0,
                    kind: PluginParamKind::Choice { options: vec![("Shape".into(), 0.0), ("Other".into(), 1.0)] },
                    display: Vec::new(),
                },
                PluginParam {
                    id: "1".into(),
                    name: "Level".into(),
                    min: 0.0,
                    max: 1.0,
                    default: 0.5,
                    kind: PluginParamKind::Number { unit: "dB".into(), integer: false },
                    display: vec![-60.0, 0.0],
                },
                PluginParam { id: "2".into(), name: "Flip".into(), min: 0.0, max: 1.0, default: 0.0, kind: PluginParamKind::Toggle, display: Vec::new() },
            ],
            inputs: 2,
            outputs: 2,
            native_layout: String::new(),
        };
        let id = plugin.effect_id();
        LISTED.store(true, Ordering::SeqCst);
        filmcraft_render::plugins::install(Arc::new(StandIn));
        filmcraft_project::plugin::set_scanned(vec![plugin]);
        Listed { id, _turn: turn }
    }
}

impl Drop for Listed {
    fn drop(&mut self) {
        LISTED.store(false, Ordering::SeqCst);
        filmcraft_project::plugin::set_scanned(Vec::new());
    }
}

impl Driver {
    fn inserts(&mut self, strip: &str) -> Vec<Value> {
        let m = self.exec("mixer.inspect", json!({}));
        let strip = m["strips"].as_array().unwrap().iter().find(|s| s["ref"] == strip).unwrap();
        strip["inserts"].as_array().cloned().unwrap_or_default()
    }

    fn clip_index(&self, clip: u64, id: &str) -> usize {
        let seq = self.harness.state().session.active_sequence().unwrap();
        let (_, item) = seq.find_item(filmcraft_project::ClipId(clip)).unwrap();
        item.effects.iter().position(|e| e.effect == id).unwrap_or_else(|| panic!("no {id}"))
    }

    /// Picks `effect` in the empty first slot of `strip`, through the Audio Plug-ins submenu.
    fn pick_plugin(&mut self, strip: &str, effect: &str) {
        let slot = format!("mixer.{strip}.fx.0");
        self.click(&slot);
        self.click(&format!("{slot}.plugins"));
        self.click(&format!("{slot}.plugins.clap"));
        self.click(&format!("{slot}.{effect}"));
        self.frames(2);
    }
}

#[test]
fn a_plugin_is_picked_for_inserts_edited_and_its_clip_parameters_start_folded() {
    let listed = Listed::new();
    let id = listed.id.as_str();
    // this plug-in has no editor of its own: a double-click opens the generic one
    HAS_EDITOR.store(false, Ordering::SeqCst);
    // frames 1/60 s apart, so two clicks are a double click
    let mut d = <Driver as crate::support::Launch>::demo_snap_off();
    d.ok("ui.set", json!({"workspace": "Audio"}));
    d.frames(3);
    d.click("mixer.showEffects");
    for strip in ["A1", "Mix"] {
        d.pick_plugin(strip, id);
        let inserts = d.inserts(strip);
        assert_eq!(inserts.first().map(|e| &e["effect"]), Some(&json!(id)), "{strip}: {inserts:?}");
    }

    // double-clicking the insert opens the generic editor, with the vendor's words untranslated
    d.ok("ui.menu.invoke", json!({"id": "app.language.italian"}));
    d.frames(3);
    let slot = d.element("mixer.A1.fx.0").expect("the filled slot");
    d.ok("ui.click", json!({"x": slot[0] + slot[2] / 2.0, "y": slot[1] + slot[3] / 2.0, "count": 2}));
    d.frames(3);
    let editor = d.elements(&format!("fxEditor.{id}."));
    let choice = editor.iter().find(|e| e["id"] == format!("fxEditor.{id}.choice.0")).unwrap_or_else(|| panic!("{editor:?}"));
    let shown = choice.to_string();
    assert!(shown.contains("Shape") && !shown.contains("Forma"), "{shown}");
    // nor in anything painted, the editor's title and the slot included
    let painted: Vec<String> = painted_texts(&d.harness).iter().map(|t| t.galley.text().to_owned()).collect();
    assert!(painted.iter().any(|t| t.contains("Shape")) && !painted.iter().any(|t| t.contains("Forma")), "{painted:?}");
    d.click(&format!("fxEditor.{id}.close"));
    d.ok("ui.menu.invoke", json!({"id": "app.language.english"}));

    // on a clip, Effect Controls folds the parameters away until asked
    d.ok("ui.set", json!({"workspace": "Effects"}));
    let clip = d.exec("sequence.inspect", json!({}))["audio"][0]["items"][0]["clip"].as_u64().unwrap();
    d.exec("sequence.linkedSelection", json!({"on": false}));
    d.exec("timeline.select", json!({"clips": [clip]}));
    d.exec("effects.apply", json!({"clips": [clip], "effect": id}));
    d.frames(3);
    for fx in ["volume", "channel_volume", "panner"] {
        d.click(&format!("effectControls.effect.{fx}.twirl"));
    }
    let section = format!("effectControls.effect.{id}.parameters");
    let row = format!("effectControls.{id}.0");
    assert!(d.has(&section), "{:?}", d.ids("effectControls."));
    assert!(!d.has(&row), "closed by default");
    d.click(&format!("{section}.twirl"));
    assert!(d.has(&row), "{:?}", d.ids("effectControls."));
    // and it stays open for this instance after the selection leaves and returns
    d.exec("timeline.select", json!({"clips": []}));
    d.frames(3);
    assert!(!d.has(&section));
    d.exec("timeline.select", json!({"clips": [clip]}));
    d.frames(3);
    assert!(d.has(&row), "remembered");
}

/// The window the stand-in host opened `at` (0 the first).
fn opened(at: usize) -> Arc<Opened> {
    EDITORS.lock().unwrap().get(at).cloned().expect("an editor window")
}

fn windows() -> usize {
    EDITORS.lock().unwrap().len()
}

impl Driver {
    /// The demo with the plug-in on the first audio clip, its group's rows in view.
    fn with_clip_plugin(id: &str) -> (Driver, u64) {
        let mut d = <Driver as crate::support::Launch>::demo_snap_off();
        d.ok("ui.set", json!({"workspace": "Effects"}));
        let clip = d.exec("sequence.inspect", json!({}))["audio"][0]["items"][0]["clip"].as_u64().unwrap();
        d.exec("sequence.linkedSelection", json!({"on": false}));
        d.exec("timeline.select", json!({"clips": [clip]}));
        d.exec("effects.apply", json!({"clips": [clip], "effect": id}));
        d.frames(3);
        for fx in ["volume", "channel_volume", "panner"] {
            d.click(&format!("effectControls.effect.{fx}.twirl"));
        }
        (d, clip)
    }

    fn clip_effect(&self, clip: u64, id: &str) -> Option<EffectInstance> {
        let seq = self.harness.state().session.active_sequence()?;
        let (_, item) = seq.find_item(filmcraft_project::ClipId(clip))?;
        item.effects.iter().find(|e| e.effect == id).cloned()
    }

    fn value(&self, clip: u64, id: &str, param: &str) -> f64 {
        self.clip_effect(clip, id).and_then(|e| e.params.get(param).map(|p| p.value.as_f64().unwrap())).expect("the parameter")
    }

    fn steps(&self) -> usize {
        self.harness.state().session.history.undo.len()
    }
}

#[test]
fn open_editor_is_offered_only_with_an_editor_and_keeps_one_window_per_effect() {
    let listed = Listed::new();
    let id = listed.id.as_str();
    HAS_EDITOR.store(false, Ordering::SeqCst);
    let (mut d, _) = Driver::with_clip_plugin(id);
    let button = format!("effectControls.effect.{id}.openEditor");
    d.click(&button);
    assert_eq!(windows(), 0, "disabled without an editor");
    HAS_EDITOR.store(true, Ordering::SeqCst);
    d.frames(3);
    d.click(&button);
    assert_eq!(windows(), 1);
    let w = opened(0);
    assert!(w.title.contains("Shape"), "{}", w.title);
    // the plug-in's own units: the choice's first value, the shown -30 dB as 0.5, the switch off
    assert_eq!(w.values, vec![0.0, 0.5, 0.0]);
    d.click(&button);
    assert_eq!((windows(), w.raised.load(Ordering::SeqCst)), (1, 1), "opening again raises it");
    assert!(!w.dropped.load(Ordering::SeqCst));
}

#[test]
fn an_editor_gesture_is_one_undo_step_and_project_changes_reach_the_editor() {
    let listed = Listed::new();
    let id = listed.id.as_str();
    let (mut d, clip) = Driver::with_clip_plugin(id);
    d.click(&format!("effectControls.effect.{id}.openEditor"));
    let w = opened(0);
    let before = d.value(clip, id, "1");
    let steps = d.steps();
    w.events.begin(1);
    w.events.value(1, 0.75);
    d.frames(2);
    w.events.value(1, 0.25);
    w.events.value(2, 1.0);
    w.events.end(1);
    d.frames(2);
    // shown values: 0.25 of -60..0 is -45
    assert!((d.value(clip, id, "1") - -45.0).abs() < 1e-9, "{}", d.value(clip, id, "1"));
    assert_eq!(d.clip_effect(clip, id).unwrap().params["2"].value, filmcraft_project::ParamValue::Bool(true));
    assert_eq!(d.steps(), steps + 1, "one gesture, one step");
    d.frames(40); // past the half second the switch, sent without a gesture, waits
    assert_eq!(d.steps(), steps + 1);
    assert!(w.sets.lock().unwrap().is_empty(), "its own edits are not sent back: {:?}", w.sets.lock().unwrap());
    d.exec("edit.undo", json!({}));
    d.frames(2);
    assert_eq!(d.value(clip, id, "1"), before);
    let sets = w.sets.lock().unwrap().clone();
    assert!(sets.contains(&(1, 0.5)) && sets.contains(&(2, 0.0)), "undo reaches the editor: {sets:?}");
    // and a change made in the Parameters rows' way
    w.sets.lock().unwrap().clear();
    d.exec("effects.setParam", json!({"clip": clip, "effect": d.clip_index(clip, id), "param": "1", "value": -6.0}));
    d.frames(2);
    let sets = w.sets.lock().unwrap().clone();
    assert!(sets.len() == 1 && sets[0].0 == 1 && (sets[0].1 - 0.9).abs() < 1e-9, "{sets:?}");
}

#[test]
fn a_value_the_editor_reports_back_is_not_an_edit() {
    let listed = Listed::new();
    let id = listed.id.as_str();
    let (mut d, clip) = Driver::with_clip_plugin(id);
    d.click(&format!("effectControls.effect.{id}.openEditor"));
    let w = opened(0);
    let at = d.clip_index(clip, id);
    for level in [-6.1, -12.3] {
        d.exec("effects.setParam", json!({"clip": clip, "effect": at, "param": "1", "value": level}));
        d.frames(2);
    }
    d.exec("edit.undo", json!({}));
    d.frames(2);
    let steps = d.steps();
    let redo = d.harness.state().session.history.redo.len();
    assert_eq!(redo, 1);
    // a UI whose widget reports what it was told, rounded to the f32 it keeps
    let (index, sent) = *w.sets.lock().unwrap().last().unwrap();
    assert_ne!(f64::from(sent as f32), sent);
    w.events.value(index, f64::from(sent as f32));
    d.frames(40);
    assert_eq!(d.steps(), steps);
    assert_eq!(d.harness.state().session.history.redo.len(), redo, "redo is kept");
}

#[test]
fn values_without_a_gesture_are_one_step_until_they_stop() {
    let listed = Listed::new();
    let id = listed.id.as_str();
    let (mut d, clip) = Driver::with_clip_plugin(id);
    d.click(&format!("effectControls.effect.{id}.openEditor"));
    let w = opened(0);
    let steps = d.steps();
    for v in [0.1, 0.2, 0.3] {
        w.events.value(1, v);
        d.frames(3);
    }
    assert_eq!(d.steps(), steps + 1);
    d.frames(60); // past the half second
    w.events.value(1, 0.4);
    d.frames(2);
    assert_eq!(d.steps(), steps + 2, "a later one is its own step");
    assert!((d.value(clip, id, "1") - -36.0).abs() < 1e-9);
}

#[test]
fn the_window_follows_its_effect_and_closes_with_it() {
    let listed = Listed::new();
    let id = listed.id.as_str();
    let (mut d, clip) = Driver::with_clip_plugin(id);
    let button = format!("effectControls.effect.{id}.openEditor");
    // the plug-in after a limiter: [limiter, plug-in]
    d.exec("effects.apply", json!({"clips": [clip], "effect": "hard_limiter"}));
    d.exec("effects.remove", json!({"clip": clip, "index": d.clip_index(clip, id)}));
    d.exec("effects.apply", json!({"clips": [clip], "effect": id}));
    d.frames(3);
    d.click(&button);
    let w = opened(0);

    // the effect before it removed: its place changes and the window stays on it
    let limiter = d.clip_index(clip, "hard_limiter");
    assert!(limiter < d.clip_index(clip, id));
    d.exec("effects.remove", json!({"clip": clip, "index": limiter}));
    d.frames(2);
    assert!(!w.dropped.load(Ordering::SeqCst));
    w.events.value(1, 0.25);
    d.frames(40);
    assert!((d.value(clip, id, "1") - -45.0).abs() < 1e-9, "{}", d.value(clip, id, "1"));
    d.exec("effects.apply", json!({"clips": [clip], "effect": id}));
    d.frames(2);

    // removing the effect closes it
    let at = d.clip_index(clip, id);
    d.exec("effects.remove", json!({"clip": clip, "index": at}));
    d.exec("effects.remove", json!({"clip": clip, "index": at}));
    d.frames(2);
    assert!(w.dropped.load(Ordering::SeqCst), "removed with its effect");

    // undoing the apply closes it too
    d.exec("effects.apply", json!({"clips": [clip], "effect": id}));
    d.frames(3);
    d.click(&button);
    let second = opened(1);
    d.exec("edit.undo", json!({}));
    d.frames(2);
    assert!(second.dropped.load(Ordering::SeqCst), "removed by undo");

    // closed by the user in the middle of a gesture: gone, and the next edit is its own step
    d.exec("effects.apply", json!({"clips": [clip], "effect": id}));
    d.frames(3);
    d.click(&button);
    let third = opened(2);
    let steps = d.steps();
    third.events.begin(1);
    third.events.value(1, 0.75);
    third.events.closed();
    d.frames(2);
    assert!(third.dropped.load(Ordering::SeqCst));
    d.exec("effects.setParam", json!({"clip": clip, "effect": d.clip_index(clip, id), "param": "1", "value": -6.0}));
    assert_eq!(d.steps(), steps + 2);

    // a new project closes what is open
    d.click(&button);
    let fourth = opened(3);
    d.exec("file.newProject", json!({"force": true}));
    d.frames(3);
    assert!(fourth.dropped.load(Ordering::SeqCst), "closed with its project");
}

#[test]
fn a_mixer_insert_opens_its_editor_and_a_gesture_on_it_is_one_step() {
    let listed = Listed::new();
    let id = listed.id.as_str();
    let mut d = <Driver as crate::support::Launch>::demo_snap_off();
    d.ok("ui.set", json!({"workspace": "Audio"}));
    d.frames(3);
    d.click("mixer.showEffects");
    d.pick_plugin("A1", id);
    let slot = d.element("mixer.A1.fx.0").expect("the filled slot");
    d.ok("ui.click", json!({"x": slot[0] + slot[2] / 2.0, "y": slot[1] + slot[3] / 2.0, "count": 2}));
    d.frames(3);
    assert_eq!(windows(), 1, "its own editor, not the generic one");
    assert!(d.ids("fxEditor.").is_empty(), "{:?}", d.ids("fxEditor."));
    let w = opened(0);
    let steps = d.steps();
    w.events.begin(1);
    w.events.value(1, 0.75);
    d.frames(2);
    w.events.value(1, 0.25);
    w.events.end(1);
    d.frames(2);
    let shown = |d: &mut Driver| d.inserts("A1")[0]["params"]["1"].clone();
    assert_eq!(d.steps(), steps + 1, "{:?}", shown(&mut d));
    assert_eq!(shown(&mut d).as_f64(), Some(-45.0), "{:?}", d.inserts("A1"));
    d.exec("edit.undo", json!({}));
    d.frames(2);
    assert_eq!(shown(&mut d).as_f64(), Some(-30.0));
    assert!(w.sets.lock().unwrap().contains(&(1, 0.5)), "{:?}", w.sets.lock().unwrap());
    // a switch is a plain setting of the insert: its gesture is one step all the same
    let steps = d.steps();
    w.events.begin(2);
    for v in [1.0, 0.0, 1.0] {
        w.events.value(2, v);
        d.frames(2);
    }
    w.events.end(2);
    d.frames(2);
    assert_eq!((d.steps(), d.inserts("A1")[0]["params"]["2"].clone()), (steps + 1, json!(true)));
    d.exec("mixer.removeInsert", json!({"strip": "A1", "slot": 0}));
    d.frames(2);
    assert!(w.dropped.load(Ordering::SeqCst), "closed with the insert");
}

#[test]
fn an_editor_is_served_while_the_window_is_hidden() {
    let listed = Listed::new();
    let id = listed.id.as_str();
    let (mut d, clip) = Driver::with_clip_plugin(id);
    d.click(&format!("effectControls.effect.{id}.openEditor"));
    let w = opened(0);
    w.events.value(1, 0.25);
    // a hidden window gets logic passes only
    let ctx = d.harness.ctx.clone();
    d.harness.state_mut().logic_inner(&ctx);
    assert!((d.value(clip, id, "1") - -45.0).abs() < 1e-9, "{}", d.value(clip, id, "1"));
}

/// Two like instances on A1, the window on the second, after a different effect.
#[test]
fn a_window_on_one_of_two_like_inserts_keeps_it_and_its_touched_lane() {
    let listed = Listed::new();
    let id = listed.id.as_str();
    let mut d = <Driver as crate::support::Launch>::demo_snap_off();
    d.ok("ui.set", json!({"workspace": "Audio"}));
    d.frames(3);
    d.click("mixer.showEffects");
    d.exec("mixer.addInsert", json!({"strip": "A1", "effect": "hard_limiter"}));
    d.exec("mixer.addInsert", json!({"strip": "A1", "effect": id}));
    d.exec("mixer.addInsert", json!({"strip": "A1", "effect": id}));
    d.frames(3);
    let slot = d.element("mixer.A1.fx.2").expect("the third slot");
    d.ok("ui.click", json!({"x": slot[0] + slot[2] / 2.0, "y": slot[1] + slot[3] / 2.0, "count": 2}));
    d.frames(3);
    let w = opened(0);
    w.events.begin(1);
    w.events.value(1, 0.75);
    d.frames(2);
    // the effect before both goes, in the middle of the gesture
    d.exec("mixer.removeInsert", json!({"strip": "A1", "slot": 0}));
    d.frames(2);
    w.events.end(1);
    d.frames(2);
    let level = |d: &mut Driver, slot: usize| d.inserts("A1")[slot]["params"]["1"].as_f64();
    assert_eq!(level(&mut d, 1), Some(-15.0), "the edited instance: {:?}", d.inserts("A1"));
    assert_ne!(level(&mut d, 0), Some(-15.0), "not its twin");
    // a value the plug-in changed by itself is set, not held on the lane
    w.events.sync(1, 0.25);
    d.frames(2);
    assert_eq!(level(&mut d, 1), Some(-45.0), "{:?}", d.inserts("A1"));
}

/// A1 with `effects` as inserts and the plug-in editor of the one in `slot` open.
fn inserts_with_editor(effects: &[&str], slot: usize) -> (Driver, Arc<Opened>) {
    let mut d = <Driver as crate::support::Launch>::demo_snap_off();
    d.ok("ui.set", json!({"workspace": "Audio"}));
    d.frames(3);
    d.click("mixer.showEffects");
    for effect in effects {
        d.exec("mixer.addInsert", json!({"strip": "A1", "effect": effect}));
    }
    d.frames(3);
    let cell = d.element(&format!("mixer.A1.fx.{slot}")).expect("the filled slot");
    let before = windows();
    d.ok("ui.click", json!({"x": cell[0] + cell[2] / 2.0, "y": cell[1] + cell[3] / 2.0, "count": 2}));
    d.frames(3);
    (d, opened(before))
}

fn a1_hold(d: &Driver, lane: &str) -> Option<f64> {
    let session = &d.harness.state().session;
    let strip = session.active_sequence().unwrap().audio_tracks[0].id;
    session.previews.live.get(strip, lane).map(|h| h.value)
}

#[test]
fn removing_one_of_two_identical_inserts_closes_only_its_own_window() {
    let listed = Listed::new();
    let id = listed.id.as_str();
    for removed in [1, 0] {
        let (mut d, w) = inserts_with_editor(&[id, id], 1);
        w.events.begin(1);
        w.events.value(1, 0.25);
        d.frames(2);
        d.exec("mixer.removeInsert", json!({"strip": "A1", "slot": removed}));
        d.frames(2);
        assert_eq!(w.dropped.load(Ordering::SeqCst), removed == 1, "removed {removed}");
        assert_eq!(a1_hold(&d, "fx.0.1").is_some(), removed == 0, "removed {removed}: only the edited twin's gesture stays");
        assert!(a1_hold(&d, "fx.1.1").is_none(), "removed {removed}");
    }
}

#[test]
fn a_removed_inserts_window_leaves_its_twins_mixer_gesture_alone() {
    let listed = Listed::new();
    let id = listed.id.as_str();
    let (mut d, w) = inserts_with_editor(&[id, id], 0);
    w.events.begin(1);
    w.events.value(1, 0.25);
    d.frames(2);
    d.exec("mixer.touch", json!({"strip": "A1", "lane": "fx.1.1", "value": -20.0}));
    d.exec("mixer.removeInsert", json!({"strip": "A1", "slot": 0}));
    d.frames(2);
    assert!(w.dropped.load(Ordering::SeqCst));
    assert_eq!(a1_hold(&d, "fx.0.1"), Some(-20.0), "the other gesture is still held");
}

#[test]
fn a_window_stays_on_its_instance_when_identical_twins_trade_places() {
    let listed = Listed::new();
    let id = listed.id.as_str();
    // (inserts, window on, move from, to, where its instance ends up)
    for (effects, slot, from, to, home) in [(vec!["hard_limiter", id, id], 2, 0, 2, 1), (vec![id, id], 0, 0, 1, 1)] {
        let (mut d, w) = inserts_with_editor(&effects, slot);
        d.exec("mixer.moveInsert", json!({"strip": "A1", "from": from, "to": to}));
        d.frames(3);
        assert!(!w.dropped.load(Ordering::SeqCst));
        w.events.begin(1);
        w.events.value(1, 0.25);
        w.events.end(1);
        d.frames(3);
        let level = |d: &mut Driver, at: usize| d.inserts("A1")[at]["params"]["1"].as_f64();
        assert_eq!(level(&mut d, home), Some(-45.0), "{effects:?}: {:?}", d.inserts("A1"));
        assert_ne!(level(&mut d, 1 - home), Some(-45.0), "{effects:?}: not its twin");
    }
}

#[test]
fn a_moved_effect_keeps_its_open_parameters_and_editor_window() {
    let listed = Listed::new();
    let id = listed.id.as_str();
    let (mut d, clip) = Driver::with_clip_plugin(id);
    d.exec("effects.apply", json!({"clips": [clip], "effect": "hard_limiter"}));
    d.frames(3);
    d.click("effectControls.effect.hard_limiter.twirl");
    let section = format!("effectControls.effect.{id}.parameters");
    d.click(&format!("{section}.twirl"));
    let row = format!("effectControls.{id}.0");
    assert!(d.has(&row));
    d.click(&format!("effectControls.effect.{id}.openEditor"));
    let w = opened(0);
    let (from, to) = (d.clip_index(clip, id), d.clip_index(clip, "hard_limiter"));
    d.exec("effects.move", json!({"clip": clip, "from": from, "to": to}));
    d.frames(3);
    assert_eq!(d.clip_index(clip, id), to);
    assert!(d.has(&row), "still open: {:?}", d.ids("effectControls."));
    assert!(!w.dropped.load(Ordering::SeqCst), "the window follows its effect");
    w.events.value(1, 0.25);
    d.frames(40);
    assert!((d.value(clip, id, "1") - -45.0).abs() < 1e-9, "{}", d.value(clip, id, "1"));
}

#[test]
fn a_moved_insert_keeps_its_editor_window() {
    let listed = Listed::new();
    let id = listed.id.as_str();
    let mut d = <Driver as crate::support::Launch>::demo_snap_off();
    d.ok("ui.set", json!({"workspace": "Audio"}));
    d.frames(3);
    d.click("mixer.showEffects");
    d.pick_plugin("A1", id);
    d.exec("mixer.addInsert", json!({"strip": "A1", "effect": "hard_limiter"}));
    d.frames(3);
    let slot = d.element("mixer.A1.fx.0").expect("the filled slot");
    d.ok("ui.click", json!({"x": slot[0] + slot[2] / 2.0, "y": slot[1] + slot[3] / 2.0, "count": 2}));
    d.frames(3);
    let w = opened(0);
    assert!(d.element("mixer.A1.fx.0.bypass").is_none(), "the double click left no menu over the editor");
    d.exec("mixer.moveInsert", json!({"strip": "A1", "from": 0, "to": 1}));
    d.frames(3);
    assert!(!w.dropped.load(Ordering::SeqCst));
    w.events.begin(1);
    w.events.value(1, 0.25);
    w.events.end(1);
    d.frames(3);
    assert_eq!(d.inserts("A1")[1]["params"]["1"].as_f64(), Some(-45.0), "{:?}", d.inserts("A1"));
}

/// Removed and put back between two passes: what the window had queued is not for the new copy.
#[test]
fn a_window_does_not_write_to_the_copy_that_took_its_effects_place() {
    let listed = Listed::new();
    let id = listed.id.as_str();
    let (mut d, w) = inserts_with_editor(&[id], 0);
    w.events.begin(1);
    w.events.value(1, 0.25);
    w.events.end(1);
    let session = &mut d.harness.state_mut().session;
    session.execute("mixer.removeInsert", json!({"strip": "A1", "slot": 0})).unwrap();
    session.execute("mixer.addInsert", json!({"strip": "A1", "effect": id})).unwrap();
    d.frames(3);
    assert!(w.dropped.load(Ordering::SeqCst), "closed with its effect");
    assert_ne!(d.inserts("A1")[0]["params"]["1"].as_f64(), Some(-45.0), "{:?}", d.inserts("A1"));
}

/// Playback stops with the gesture still queued: it is part of the automation pass.
#[test]
fn a_gesture_queued_when_the_pass_ends_is_recorded() {
    let listed = Listed::new();
    let id = listed.id.as_str();
    let (mut d, w) = inserts_with_editor(&[id], 0);
    d.exec("mixer.setStrip", json!({"strip": "A1", "mode": "Touch"}));
    d.exec("mixer.recordStart", json!({}));
    w.events.begin(1);
    w.events.value(1, 0.25);
    w.events.end(1);
    d.harness.state_mut().stop();
    let session = &d.harness.state().session;
    let strip = &session.active_sequence().unwrap().audio_tracks[0];
    let recorded = |k: &filmcraft_project::Keyframe| matches!(k.value, filmcraft_project::ParamValue::Float(v) if (v + 45.0).abs() < 1e-9);
    assert!(strip.effects[0].params["1"].keyframes.iter().any(recorded), "{:?}", strip.effects[0].params["1"]);
    assert!(a1_hold(&d, "fx.0.1").is_none(), "nothing is left held");
}

/// An automation pass left running in one sequence: an editor on another sequence's like insert
/// edits that sequence, and nothing of it enters the pass.
#[test]
fn an_editor_on_another_sequence_stays_out_of_the_running_pass() {
    let listed = Listed::new();
    let id = listed.id.as_str();
    let mut d = <Driver as crate::support::Launch>::demo_snap_off();
    d.ok("ui.set", json!({"workspace": "Audio"}));
    d.frames(3);
    d.click("mixer.showEffects");
    let first = d.harness.state().session.state.active_sequence.unwrap();
    d.exec("mixer.addInsert", json!({"strip": "Mix", "effect": id}));
    d.exec("mixer.setStrip", json!({"strip": "Mix", "mode": "Touch"}));
    d.exec("mixer.recordStart", json!({}));
    d.exec("file.newSequence", json!({}));
    assert_ne!(d.harness.state().session.state.active_sequence, Some(first));
    d.exec("mixer.addInsert", json!({"strip": "Mix", "effect": id}));
    d.frames(3);
    let cell = d.element("mixer.Mix.fx.0").expect("the filled slot");
    let before = windows();
    d.ok("ui.click", json!({"x": cell[0] + cell[2] / 2.0, "y": cell[1] + cell[3] / 2.0, "count": 2}));
    d.frames(3);
    let w = opened(before);
    w.events.begin(1);
    w.events.value(1, 0.25);
    d.frames(2);
    w.events.end(1);
    d.frames(2);
    assert_eq!(d.inserts("Mix")[0]["params"]["1"].as_f64(), Some(-45.0), "set in the editor's sequence");
    d.exec("mixer.setValue", json!({"strip": "Mix", "lane": "fx.0.1", "value": -10.0}));
    assert_eq!(d.inserts("Mix")[0]["params"]["1"].as_f64(), Some(-10.0), "a command's value too");
    d.exec("mixer.recordStop", json!({}));
    d.exec("sequence.open", json!({"item": first.0}));
    d.frames(2);
    let seq = d.harness.state().session.active_sequence().unwrap();
    let mix = seq.strip(filmcraft_project::mixer::MASTER_STRIP).unwrap();
    let level = &mix.effects[0].params["1"];
    assert!(level.keyframes.is_empty() && level.value == filmcraft_project::ParamValue::Float(-30.0), "{level:?}");
}
