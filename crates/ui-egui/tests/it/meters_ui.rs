//! The Audio Meters panel and audio scrubbing, driven headless through the control channel.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};

use crate::support::{Drive, build, builder, demo_session, driver, start};
use filmcraft_ui_egui::{AudioOut, FilmcraftApp};
use serde_json::{Value, json};

type Fill = Box<dyn FnMut(&mut [f32], usize) + Send>;

/// An output that keeps the callback it was started with, for the test to pull samples from.
struct Out {
    fill: Arc<Mutex<Option<Fill>>>,
    starts: Arc<AtomicUsize>,
}

impl AudioOut for Out {
    fn start(&mut self, fill: Fill) -> Result<u32, String> {
        *self.fill.lock().unwrap() = Some(fill);
        self.starts.fetch_add(1, Ordering::Relaxed);
        Ok(48_000)
    }
    fn stop(&mut self) {
        *self.fill.lock().unwrap() = None;
    }
    fn sample_rate(&self) -> u32 {
        48_000
    }
    fn played_frames(&self) -> Option<u64> {
        None
    }
}

driver! {
    Driver {
        fill: Arc<Mutex<Option<Fill>>>,
        /// How many times the output was started.
        starts: Arc<AtomicUsize>,
    }
}

impl Driver {
    fn demo() -> Self {
        let mut session = demo_session();
        session.prefs.audio.scrub_audio = true;
        let (tx, rx) = channel();
        let fill = Arc::new(Mutex::new(None));
        let starts = Arc::new(AtomicUsize::new(0));
        let mut app = FilmcraftApp::new(session, &egui::Context::default()).with_control(rx);
        app.audio = Some(Box::new(Out { fill: fill.clone(), starts: starts.clone() }));
        let harness = build(builder(), app);
        start(Driver { harness, tx, fill, starts })
    }
    fn element(&mut self, id: &str) -> Option<Value> {
        let v = self.ok("ui.elements", json!({"prefix": id}));
        v.as_array().unwrap().iter().find(|e| e["id"] == id).cloned()
    }
    /// The level the left bar shows, in dB.
    fn left_db(&mut self) -> f32 {
        let host = craft::ui::runtime::windows::WindowHost::of(&self.harness.ctx);
        let tree = host.access_tree_view(egui::ViewportId::ROOT).expect("access tree");
        let node = tree.keys().into_iter().find(|&node| tree.key_of(node) == Some("audioMeters.channel.L")).expect("left channel");
        tree.numeric_of(node).and_then(|numeric| numeric.value).expect("left channel level") as f32
    }
}

/// Dragging the playhead along the ruler with audio scrubbing on plays grains of the sequence, and
/// the meters show them, as they do in playback.
#[test]
fn the_meters_move_while_scrubbing() {
    let mut d = Driver::demo();
    assert_eq!(d.left_db(), -90.0, "silent before");
    let ruler = d.element("timeline.ruler").expect("the Timeline ruler");
    let r = &ruler["rect"];
    let (x, y, w) = (r[0].as_f64().unwrap() as f32, r[1].as_f64().unwrap() as f32 + r[3].as_f64().unwrap() as f32 / 2.0, r[2].as_f64().unwrap() as f32);
    let (from, to) = (egui::pos2(x + w * 0.2, y), egui::pos2(x + w * 0.3, y));
    d.harness.input_mut().events.push(egui::Event::PointerMoved(from));
    d.harness.input_mut().events.push(egui::Event::PointerButton {
        pos: from,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: Default::default(),
    });
    d.frames(1);
    d.harness.input_mut().events.push(egui::Event::PointerMoved(to));
    // the playhead moves in this frame; the next one hears it
    d.frames(2);
    // the device asks for the grain
    {
        let mut fill = d.fill.lock().unwrap();
        let f = fill.as_mut().expect("scrubbing opened the output");
        let mut buf = vec![0.0; 4096 * 2];
        f(&mut buf, 2);
        assert!(buf.iter().any(|s| *s != 0.0), "the grain has sound");
    }
    d.frames(2);
    let db = d.left_db();
    assert!(db > -60.0, "the meter shows the grain: {db} dB");
    d.harness.input_mut().events.push(egui::Event::PointerButton {
        pos: to,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: Default::default(),
    });
    d.frames(1);
}

/// A drag along a scrub bar moves the playhead on every frame; the output stream is opened once
/// for the whole drag and only re-aimed, as the module promises, not stopped and reopened per
/// frame (which made a monitor's scrub bar stutter while its timecode scrubbed smoothly).
#[test]
fn dragging_a_scrub_bar_keeps_one_output_stream_open() {
    for id in ["program.scrubBar", "timeline.ruler"] {
        let mut d = Driver::demo();
        let bar = d.element(id).unwrap_or_else(|| panic!("{id}"));
        let r = &bar["rect"];
        let (x, y, w) = (r[0].as_f64().unwrap() as f32, r[1].as_f64().unwrap() as f32 + r[3].as_f64().unwrap() as f32 / 2.0, r[2].as_f64().unwrap() as f32);
        let at = |f: f32| egui::pos2(x + w * f, y);
        d.harness.input_mut().events.push(egui::Event::PointerMoved(at(0.2)));
        d.harness.input_mut().events.push(egui::Event::PointerButton {
            pos: at(0.2),
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: Default::default(),
        });
        d.frames(2);
        let before = d.starts.load(Ordering::Relaxed);
        for i in 1..=8 {
            d.harness.input_mut().events.push(egui::Event::PointerMoved(at(0.2 + 0.03 * i as f32)));
            d.frames(2);
        }
        {
            let mut fill = d.fill.lock().unwrap();
            let f = fill.as_mut().unwrap_or_else(|| panic!("{id}: the output is open during the drag"));
            let mut buf = vec![0.0; 4096 * 2];
            f(&mut buf, 2);
            assert!(buf.iter().any(|s| *s != 0.0), "{id}: the drag plays a grain");
        }
        d.harness.input_mut().events.push(egui::Event::PointerButton {
            pos: at(0.44),
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: Default::default(),
        });
        d.frames(1);
        let starts = d.starts.load(Ordering::Relaxed);
        assert!(starts >= 1, "{id}: the drag opened the output");
        assert!(starts - before.min(starts) <= 1, "{id}: the output was restarted {} times during the drag", starts - before.min(starts));
    }
}

/// A take can record while playback is stopped (`audio.voiceover.start` is a command like any
/// other); scrubbing a bar ends it, as every other way of stopping does.
#[test]
fn a_scrub_ends_a_take_that_records_while_stopped() {
    for id in ["program.scrubBar", "timeline.ruler"] {
        let mut d = Driver::demo();
        d.ok("engine.execute", json!({"command": "audio.voiceover.start", "params": {"track": "A1", "time": 0, "preroll": 0}}));
        d.frames(2);
        assert!(d.harness.state().session.voiceover.recording(), "{id}: the take records");
        assert_eq!(d.ok("ui.inspect", json!({}))["playback"]["playing"], json!(false), "{id}: nothing plays");
        let bar = d.element(id).unwrap_or_else(|| panic!("{id}"));
        let r = &bar["rect"];
        let (x, y, w) = (r[0].as_f64().unwrap() as f32, r[1].as_f64().unwrap() as f32 + r[3].as_f64().unwrap() as f32 / 2.0, r[2].as_f64().unwrap() as f32);
        let at = |f: f32| egui::pos2(x + w * f, y);
        d.harness.input_mut().events.push(egui::Event::PointerMoved(at(0.2)));
        d.harness.input_mut().events.push(egui::Event::PointerButton {
            pos: at(0.2),
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: Default::default(),
        });
        d.frames(2);
        d.harness.input_mut().events.push(egui::Event::PointerMoved(at(0.3)));
        d.frames(2);
        assert!(!d.harness.state().session.voiceover.recording(), "{id}: the scrub ended the take: {}", d.harness.state().ui.status);
        d.harness.input_mut().events.push(egui::Event::PointerButton {
            pos: at(0.3),
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: Default::default(),
        });
        d.frames(1);
    }
}

/// Releasing a meter hold leaves no held level behind: the stopped Mix meter is back at silence on
/// the next frame, not decaying from the held 0 dB.
#[test]
fn a_released_meter_hold_leaves_no_level_behind() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"meters": {"hold": {"Mix": [[0.0, 0.0], [0.0, 0.0]]}}}));
    d.frames(2);
    assert!(d.left_db() > -1.0, "the hold shows: {} dB", d.left_db());
    d.ok("ui.set", json!({"meters": null}));
    d.frames(1);
    assert_eq!(d.left_db(), -90.0, "silent again once released");
}

/// The meters show one bar per channel of the current Mix, even when the levels at hand are of
/// another width (stereo levels after a switch to 5.1).
#[test]
fn the_meters_follow_the_mix_width_over_cached_levels() {
    let mut d = Driver::demo();
    let bars = |d: &mut Driver| {
        let host = craft::ui::runtime::windows::WindowHost::of(&d.harness.ctx);
        let tree = host.access_tree_view(egui::ViewportId::ROOT).expect("access tree");
        tree.keys().into_iter().filter(|&node| tree.key_of(node).is_some_and(|key| key.starts_with("audioMeters.channel."))).count()
    };
    d.ok("ui.set", json!({"meters": {"hold": {"Mix": [[-6.0, -3.0], [-6.0, -3.0]]}}}));
    d.frames(2);
    assert_eq!(bars(&mut d), 2);
    d.exec("sequence.settings", json!({"mix": "5.1"}));
    d.frames(2);
    assert_eq!(bars(&mut d), 6, "a bar per channel of the 5.1 Mix");
}
