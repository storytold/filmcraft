//! Headless UI tests of the Audio Track Mixer, Audio Clip Mixer and timeline track keyframes: the
//! real `FilmcraftApp` under `egui_kittest`, driven by automation id and by frame-by-frame pointer
//! input (a fader drag spans several frames, as with a mouse).
//!
//! Set `FILMCRAFT_UI_SNAPSHOT_DIR=<dir>` to also render the window offscreen with wgpu and write PNGs
//! there (`mixer-*.png`); without it no GPU is needed.

use std::sync::mpsc::channel;

use crate::support::{Drive, build, builder, demo_session, driver, save_snapshot, start, with_snapshots};
use egui_kittest::kittest::Queryable as _;
use filmcraft_ui_egui::{FilmcraftApp, playback_mix};
use serde_json::{Value, json};

driver!(Driver);

impl Driver {
    fn demo() -> Self {
        Self::demo_with_step_dt(None)
    }

    fn demo_with_step_dt(step_dt: Option<f32>) -> Self {
        Self::demo_with_builder(builder(), step_dt)
    }

    fn demo_at_size(size: egui::Vec2) -> Self {
        Self::demo_with_builder(builder().with_size(size), None)
    }

    fn demo_with_builder(mut b: egui_kittest::HarnessBuilder<FilmcraftApp>, step_dt: Option<f32>) -> Self {
        let session = demo_session();
        let (tx, rx) = channel();
        let app = FilmcraftApp::new(session, &egui::Context::default()).with_control(rx);
        if let Some(dt) = step_dt {
            b = b.with_step_dt(dt);
        }
        let harness = build(with_snapshots(b), app);
        start(Driver { harness, tx })
    }

    /// Press on `id`, move `dy` pixels over several frames (calling `between` before each move and
    /// once more, with `steps`, before the release), release.
    fn drag_frames(&mut self, id: &str, dy: f32, steps: usize, between: impl FnMut(&mut Self, usize)) {
        self.drag_frames_by(id, egui::vec2(0.0, dy), steps, between);
    }

    /// [`drag_frames`](Self::drag_frames) moving by `delta` in both directions.
    fn drag_frames_by(&mut self, id: &str, delta: egui::Vec2, steps: usize, mut between: impl FnMut(&mut Self, usize)) {
        let r = self.element(id).unwrap_or_else(|| panic!("no element {id}"));
        let mut p = egui::pos2(r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
        let push = |d: &mut Self, e: egui::Event| d.harness.input_mut().events.push(e);
        push(self, egui::Event::PointerMoved(p));
        self.frames(1);
        push(self, egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
        self.frames(1);
        for i in 0..steps {
            between(self, i);
            p += delta / steps as f32;
            push(self, egui::Event::PointerMoved(p));
            self.frames(1);
        }
        between(self, steps);
        push(self, egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() });
        self.frames(2);
    }

    fn rack_rect(&mut self, id: &str) -> Option<egui::Rect> {
        let element = self.find_element(id)?;
        let r = element["rect"].as_array()?;
        Some(crate::support::egui_rect([r.first()?.as_f64()?, r.get(1)?.as_f64()?, r.get(2)?.as_f64()?, r.get(3)?.as_f64()?]))
    }

    fn rack_contains(&mut self, rack: &str, id: &str) -> bool {
        let Some(viewport) = self.rack_rect(rack) else { return false };
        self.rack_rect(id).is_some_and(|target| viewport.is_positive() && target.is_positive() && viewport.contains_rect(target))
    }

    /// Scroll in small steps until the whole slot is inside the actual rack viewport.
    fn scroll_rack_to(&mut self, rack: &str, id: &str) -> usize {
        let first = format!("{}.fx.0", rack.trim_end_matches(".slotRack"));
        let initial = (self.rack_rect(rack), self.rack_rect(id), self.rack_rect(&first));
        for step in 0..40 {
            if self.rack_contains(rack, id) {
                return step;
            }
            let r = self.rack_rect(rack).expect("visible rack");
            let dy = if self.rack_rect(id).is_some_and(|target| target.top() < r.top()) { 20.0 } else { -20.0 };
            self.ok("ui.scroll", json!({"x": r.center().x, "y": r.center().y, "dy": dy}));
            self.frames(3);
        }
        let final_bounds = (self.rack_rect(rack), self.rack_rect(id), self.rack_rect(&first));
        panic!("{id} did not become available in {rack}: (viewport, target, first effect) {initial:?} -> {final_bounds:?}");
    }

    fn undo_len(&mut self) -> usize {
        self.exec("history.list", json!({}))["undo"].as_array().unwrap().len()
    }

    fn strip(&mut self, r: &str) -> Value {
        let m = self.exec("mixer.inspect", json!({}));
        m["strips"].as_array().unwrap().iter().find(|s| s["ref"] == r).cloned().unwrap_or(Value::Null)
    }
}

/// The rack keeps the fader available and exposes the next actions even in a short workspace.
#[test]
fn effects_and_sends_rack_is_named_and_scrolls_without_hiding_the_fader() {
    for size in [egui::vec2(1600.0, 1100.0), egui::vec2(1120.0, 800.0)] {
        let mut d = Driver::demo_at_size(size);
        d.ok("ui.set", json!({"workspace": "Audio"}));
        d.frames(3);
        let toggle = d.find_element("mixer.showEffects").expect("named disclosure");
        assert_eq!(toggle["label"], "Effects & Sends");
        let widget = toggle["widgetId"].clone();
        d.ok("ui.focus", json!({"id": widget}));
        d.ok("ui.key", json!({"key": "Enter"}));
        d.frames(3);
        let first = d.find_element("mixer.A1.fx.0").expect("first effect slot");
        assert_eq!(first["label"], "Add Effect");
        let fader = d.element("mixer.A1.fader").expect("fader remains available");
        let meter = d.element("mixer.A1.meter").expect("meter remains available");
        assert!(fader[3] > 0.0 && meter[3] > 0.0);
        let before = d.strip("A1")["volumeDb"].as_f64().unwrap();
        d.drag_frames("mixer.A1.fader", 30.0, 4, |_, _| {});
        assert!(d.strip("A1")["volumeDb"].as_f64().unwrap() < before, "visible fader accepts a pointer drag");
        let fader_rect = d.rack_rect("mixer.A1.fader").expect("thumb bounds after drag");
        let gain = d.strip("A1")["volumeDb"].as_f64().unwrap();
        let steps = d.scroll_rack_to("mixer.A1.slotRack", "mixer.A1.send.0");
        if size == egui::vec2(1120.0, 800.0) {
            assert!(steps > 0, "wheel reveals the send in the short panel");
            let after = d.rack_rect("mixer.A1.fader").expect("fader bounds after scrolling");
            assert!(
                after.is_positive() && after.min.distance(fader_rect.min) < 1.0 && after.max.distance(fader_rect.max) < 1.0,
                "fader stays in place after scrolling: {fader_rect:?} -> {after:?}"
            );
            let panel = d.rack_rect("panel.AudioTrackMixer").expect("visible mixer panel");
            assert!(panel.contains(after.center()), "the fader hit point is inside the mixer panel");
            let before = d.strip("A1")["volumeDb"].as_f64().unwrap();
            assert!((before - gain).abs() < 0.000001, "rack scrolling leaves gain unchanged");
            // Drag the visible thumb back toward its original gain after scrolling.
            d.drag_frames("mixer.A1.fader", -30.0, 4, |_, _| {});
            assert!(d.strip("A1")["volumeDb"].as_f64().unwrap() > before, "the visible fader still accepts a pointer drag after scrolling");
        }
        assert_eq!(d.find_element("mixer.A1.send.0").expect("first send slot")["label"], "Add Send");
        assert!(d.elements("mixer.Mix.send.").is_empty(), "Mix has no sends");
        assert!(d.element("mixer.A1.fader").is_some(), "scrolling the rack leaves the fader in place");
    }
}

/// Tracks with different occupancy share rack coordinates when either rack is scrolled.
#[test]
fn effects_and_sends_stay_aligned_when_either_track_scrolls() {
    let mut d = Driver::demo_at_size(egui::vec2(1600.0, 850.0));
    d.exec("mixer.addInsert", json!({"strip": "A1", "effect": "amplify"}));
    d.exec("mixer.addInsert", json!({"strip": "A1", "effect": "highpass"}));
    d.exec("mixer.addInsert", json!({"strip": "A2", "effect": "amplify"}));
    d.exec("mixer.addSubmix", json!({"name": "First"}));
    d.exec("mixer.addSubmix", json!({"name": "Second"}));
    d.exec("mixer.addSend", json!({"strip": "A1", "target": "S1"}));
    d.exec("mixer.addSend", json!({"strip": "A2", "target": "S1"}));
    d.exec("mixer.addSend", json!({"strip": "A2", "target": "S2"}));
    d.ok("ui.set", json!({"workspace": "Audio"}));
    d.frames(3);
    d.click("mixer.showEffects");
    let aligned = |d: &mut Driver, slot: &str| {
        let a = d.element(&format!("mixer.A1.{slot}")).expect("A1 visible");
        let b = d.element(&format!("mixer.A2.{slot}")).expect("A2 visible");
        assert!(a[0] + a[2] < b[0] && (a[1] - b[1]).abs() < 1.0, "distinct visible tracks at the same row: {a:?}, {b:?}");
        a
    };
    let first = aligned(&mut d, "fx.0");
    aligned(&mut d, "fx.1");
    assert!(d.scroll_rack_to("mixer.A2.slotRack", "mixer.A2.send.0") > 0, "wheel moves the second rack");
    d.frames(3);
    let send = aligned(&mut d, "send.0");
    aligned(&mut d, "send.1");
    // The Mix strip has no sends and must not pull the shared position back.
    assert!(d.element("mixer.Mix.fader").is_some(), "Mix is visible too");
    d.frames(10);
    let settled = aligned(&mut d, "send.0");
    assert!((settled[1] - send[1]).abs() < 1.0, "Mix cannot reset the shared rack");
    d.ok("ui.scroll", json!({"x": send[0] + send[2] / 2.0, "y": send[1] + send[3] / 2.0, "dy": 2000.0}));
    d.frames(5);
    let restored = aligned(&mut d, "fx.0");
    assert!((restored[1] - first[1]).abs() < 1.0, "scrolling A1 restores both racks");
    assert!(d.find_element("mixer.A2.fx.2").is_none(), "unavailable slots have no controls");
}

/// Tab navigation reveals a clipped send without a pointer or a wheel gesture.
#[test]
fn keyboard_focus_reveals_a_clipped_rack_slot() {
    let mut d = Driver::demo_at_size(egui::vec2(1120.0, 800.0));
    d.ok("ui.set", json!({"workspace": "Audio"}));
    d.frames(3);
    d.click("mixer.showEffects");
    assert!(!d.rack_contains("mixer.A1.slotRack", "mixer.A1.send.0"), "send starts outside the short rack");
    let first = d.find_element("mixer.A1.fx.0").expect("first effect action");
    d.ok("ui.focus", json!({"id": first["widgetId"]}));
    d.frames(2);
    d.ok("ui.key", json!({"key": "Tab"}));
    d.frames(4);
    let focus = d.ok("ui.inspect", json!({}))["keyboardFocus"].clone();
    assert_eq!(focus["elementIds"], json!(["mixer.A1.send.0"]), "Tab reaches the next available action: {focus}");
    let viewport = d.rack_rect("mixer.A1.slotRack");
    let target = d.rack_rect("mixer.A1.send.0");
    let first = d.rack_rect("mixer.A1.fx.0");
    assert!(d.rack_contains("mixer.A1.slotRack", "mixer.A1.send.0"), "focused send is inside the viewport: {viewport:?}, {target:?}, first effect {first:?}");
}

/// The visible Add action and occupied menus still drive the same insert commands.
#[test]
fn effects_rack_add_bypass_and_remove_use_the_slot_menu() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Audio"}));
    d.frames(3);
    d.click("mixer.showEffects");
    d.click("mixer.A1.fx.0");
    d.click("mixer.A1.fx.0.folder.Amplitude and Compression");
    d.click("mixer.A1.fx.0.amplify");
    assert_eq!(d.harness.state().session.active_sequence().unwrap().audio_tracks[0].effects[0].effect, "amplify");
    d.click("mixer.A1.fx.0");
    d.click("mixer.A1.fx.0.bypass");
    assert!(!d.harness.state().session.active_sequence().unwrap().audio_tracks[0].effects[0].enabled);
    d.click("mixer.A1.fx.0");
    d.click("mixer.A1.fx.0.remove");
    assert!(d.harness.state().session.active_sequence().unwrap().audio_tracks[0].effects.is_empty());
    assert_eq!(d.find_element("mixer.A1.fx.0").unwrap()["label"], "Add Effect");
}

#[test]
fn track_mixer_controls_by_id_and_by_drag() {
    use filmcraft_project::mixer::LANE_VOLUME;
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Audio"}));
    d.frames(3);
    let before = d.strip("A1")["volumeDb"].as_f64().unwrap();
    let track = d.harness.state().session.active_sequence().unwrap().audio_tracks[0].id;
    let undo = d.undo_len();
    let mut heard_live = false;
    d.drag_frames("mixer.A1.fader", 60.0, 6, |d, i| {
        if i > 0 {
            heard_live |= d.harness.state().session.previews.live.get(track, LANE_VOLUME).is_some_and(|value| value.value < before);
        }
    });
    assert!(heard_live, "the held fader must affect the live mix");
    assert!(d.strip("A1")["volumeDb"].as_f64().unwrap() < before);
    assert_eq!(d.undo_len(), undo + 1, "one undo step for the drag");
    d.exec("edit.undo", json!({}));
    assert_eq!(d.strip("A1")["volumeDb"].as_f64().unwrap(), before);
}

#[test]
fn recording_a_touch_pass_from_the_fader() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Audio"}));
    d.frames(3);
    d.exec("mixer.setStrip", json!({"strip": "A1", "mode": "Touch"}));
    d.exec("playhead.set", json!({"seconds": 1.0}));
    d.exec("mixer.recordStart", json!({}));
    // the playhead advances while the fader is held (as during playback)
    d.drag_frames("mixer.A1.fader", 80.0, 8, |d, i| {
        d.exec("playhead.set", json!({"seconds": 1.0 + 0.1 * i as f64}));
    });
    let held_lanes = d.strip("A1")["lanes"].clone();
    assert!(held_lanes.as_object().is_none_or(|m| m.is_empty()), "nothing written until the pass ends");
    d.exec("playhead.set", json!({"seconds": 3.0}));
    let r = d.exec("mixer.recordStop", json!({}));
    assert_eq!(r["lanes"], 1, "{r}");
    let a1 = d.strip("A1");
    let kfs = a1["lanes"]["volume"].as_array().unwrap().clone();
    assert!(kfs.len() >= 3, "{kfs:?}");
    // the lane in the timeline: header button → Volume
    d.click("timeline.track.A1.keyframes");
    d.click("timeline.track.A1.keyframes.volume");
    let ids = d.ids("timeline.track.A1.lane");
    assert!(ids.iter().any(|i| i == "timeline.track.A1.lane"), "{ids:?}");
    assert!(ids.iter().filter(|i| i.contains(".kf.")).count() >= 1, "diamonds: {ids:?}");
    // the pen tool adds a keyframe on the lane
    d.ok("ui.set", json!({"tool": "Pen"}));
    d.frames(2);
    let lane = d.element("timeline.track.A1.lane").unwrap();
    d.ok("ui.click", json!({"x": lane[0] + lane[2] * 0.9, "y": lane[1] + lane[3] * 0.5}));
    d.frames(3);
    let n = d.strip("A1")["lanes"]["volume"].as_array().unwrap().len();
    assert_eq!(n, kfs.len() + 1, "pen click adds a track keyframe");
    d.ok("ui.set", json!({"tool": "Selection"}));
    d.snapshot("mixer-timeline-track-keyframes", Some("timeline.track.A"));
    d.snapshot("mixer-audio-workspace", None);
}

#[test]
fn clip_mixer_strips_follow_the_playhead() {
    let mut d = Driver::demo();
    d.ok("ui.panel.show", json!({"panel": "AudioClipMixer"}));
    d.frames(3);
    let ids = d.ids("clipMixer.");
    assert!(ids.iter().any(|i| i == "clipMixer.A1.fader"), "{ids:?}");
    d.exec("playhead.set", json!({"seconds": 1.0}));
    d.drag_frames("clipMixer.A1.fader", 40.0, 5, |_, _| {});
    let seq = d.exec("sequence.inspect", json!({}));
    let fx = &seq["audio"][0]["items"][0]["effects"];
    let vol = fx.as_array().unwrap().iter().find(|e| e["effect"] == "volume").unwrap();
    let level: f64 = vol["params"]["level"]["value"].as_str().and_then(|v| v.strip_prefix("Float(")?.strip_suffix(')')?.parse().ok()).unwrap();
    assert!(level < -8.0, "clip volume lowered from the demo's -8 dB: {level}");
    d.snapshot("mixer-clip-mixer", Some("clipMixer."));
}

#[test]
fn audio_gain_dialog_normalizes_the_selection() {
    let mut d = Driver::demo();
    let seq = d.exec("sequence.inspect", json!({}));
    let clip = seq["audio"][0]["items"][0]["clip"].as_u64().unwrap();
    d.exec("timeline.select", json!({"clips": [clip]}));
    d.ok("ui.menu.invoke", json!({"id": "clip.audioGain"}));
    d.frames(3);
    d.click("audioGain.normalizeMax");
    d.click("audioGain.ok");
    d.frames(2);
    let pk = d.exec("clip.audioPeak", json!({"clips": [clip]}));
    assert!(pk["peakDb"].as_f64().unwrap().abs() < 0.05, "normalized to 0 dB: {pk}");
    assert!(d.ok("ui.inspect", json!({}))["dialogs"].as_array().is_some_and(Vec::is_empty), "dialog closed");
}

/// #1062: after Stop, the meter must request repaints while it releases, then let the window sleep.
#[test]
fn paused_meters_repaint_without_input_and_settle_after_release() {
    const STEP: f32 = 0.1;
    for workspace in ["Editing", "Audio"] {
        let mut d = Driver::demo_with_step_dt(Some(STEP));
        d.ok("ui.set", json!({"workspace": workspace}));
        // The app has already aligned its host clock to egui. Move egui ahead of wall time for
        // this replay, then let kittest advance it by STEP on every frame, including run().
        let ahead = d.harness.ctx.input(|i| i.time) + 10_000.0;
        d.harness.input_mut().time = Some(ahead);
        d.frames(1);
        d.harness.input_mut().time = None;
        d.ok("ui.playback", json!({"action": "play"}));
        d.frames(10);
        // The headless app gets meter samples from the loudness mix after preroll.
        for _ in 0..40 {
            if d.harness.state().meters.values().flatten().any(|meter| meter.level > -90.0) {
                break;
            }
            d.frames(1);
        }
        assert!(d.harness.state().meters.values().flatten().any(|meter| meter.level > -90.0), "{workspace}: the demo must feed the meters");
        d.ok("ui.playback", json!({"action": "stop"}));
        assert!(!d.harness.state().playback.playing);
        let stopped_at = d.harness.ctx.input(|i| i.time);
        save_snapshot(&mut d, 0, &format!("meters-{workspace}-paused-start.png"));
        for _ in 0..3 {
            d.harness.step();
            if d.harness.state().meters.values().flatten().any(|meter| meter.level > -90.0 || meter.peak > -90.0) {
                assert_eq!(d.harness.output().viewport_output[&egui::ViewportId::ROOT].repaint_delay, std::time::Duration::ZERO);
            }
        }
        if workspace == "Audio" {
            // Publish one last real mix block with no device or worker race. The paused meter
            // must drain these peaks without letting them restart either bar.
            let session = &d.harness.state().session;
            let seq = session.state.active_sequence.expect("demo sequence");
            let rate = session.active_sequence().expect("demo sequence settings").settings.sample_rate;
            let mut block = [0.0; 2048];
            playback_mix(session, seq, rate)(i64::from(rate / 2), &mut block, 2);
            assert!(block.iter().any(|sample| sample.abs() > 1e-4), "the late mix block must be audible");
        }
        d.harness.step();
        let elapsed = d.harness.ctx.input(|i| i.time) - stopped_at;
        assert!((elapsed - 0.4).abs() < 1e-6, "{workspace}: expected 0.4 s of virtual time, got {elapsed}");
        assert!(d.harness.state().session.previews.live.take_meters().is_empty(), "{workspace}: paused meters must drain pending peaks");
        let meters = &d.harness.state().meters;
        assert!(meters.values().flatten().all(|meter| meter.level <= -90.0 && meter.peak <= -90.0), "{workspace}: still falling 0.4 s after Stop");
        // Harness::run follows immediate repaint requests, adding no mouse or keyboard input.
        let steps = d.harness.run();
        // Inspect both values that drive the bars: a silent level alone must not strand its
        // slower peak hold. No new frames or pointer events are injected to read this state.
        let meters = &d.harness.state().meters;
        assert!(!meters.is_empty());
        assert!(
            meters.values().flatten().all(|meter| meter.level <= -90.0 && meter.peak <= -90.0),
            "{workspace}: meters stopped after {steps} requested frames"
        );
        assert_ne!(
            d.harness.output().viewport_output[&egui::ViewportId::ROOT].repaint_delay,
            std::time::Duration::ZERO,
            "{workspace}: silent meters must not keep repainting"
        );
        d.snapshot(&format!("meters-{workspace}-paused-silent"), None);
    }
}

/// During playback (an automation pass) a drag of the Timeline's Mix level is one held gesture:
/// with nothing to record it changes the level once, as one undo step; in Touch it is written as
/// automation when the pass ends and returns from where it was let go.
#[test]
fn timeline_mix_drag_during_playback_is_one_gesture() {
    use filmcraft_project::mixer::{LANE_VOLUME, MASTER_STRIP};
    let mut d = Driver::demo();
    let mix = |d: &mut Driver| d.harness.state().session.active_sequence().unwrap().master_volume_db;
    d.frames(2);
    // Read, no automation: a plain control
    d.exec("mixer.recordStart", json!({}));
    let before = d.undo_len();
    d.drag_frames_by("timeline.mix.volume", egui::vec2(-60.0, 0.0), 6, |_, _| {});
    assert_eq!(d.undo_len(), before + 1, "one undo step for the drag");
    let down = mix(&mut d);
    assert!(down < -0.5, "the drag lowered the Mix fader: {down}");
    d.exec("mixer.recordStop", json!({}));
    d.exec("edit.undo", json!({}));
    assert_eq!(mix(&mut d), 0.0);
    // Touch: held while the playhead moves, written when the pass ends
    d.exec("mixer.setStrip", json!({"strip": "Mix", "mode": "Touch"}));
    d.exec("playhead.set", json!({"seconds": 1.0}));
    d.exec("mixer.recordStart", json!({}));
    // the last call moves the playhead after the last drag update, before the release
    let (mut held, mut last_move, mut released) = (None, 0, 0);
    d.drag_frames_by("timeline.mix.volume", egui::vec2(-60.0, 0.0), 6, |d, i| {
        last_move = released;
        d.exec("playhead.set", json!({"seconds": 1.0 + 0.1 * i as f64}));
        let s = &d.harness.state().session;
        released = s.playhead().0;
        held = s.previews.live.get(MASTER_STRIP, LANE_VOLUME).map(|o| o.value);
    });
    let held = held.expect("the drag holds the Mix fader");
    assert!(held < -0.5, "{held}");
    assert!(released > last_move, "the playhead moved between the last drag update and the release");
    assert!(d.strip("Mix")["lanes"].as_object().is_none_or(|m| m.is_empty()), "nothing written until the pass ends");
    d.exec("playhead.set", json!({"seconds": 3.0}));
    let r = d.exec("mixer.recordStop", json!({}));
    assert_eq!(r["lanes"], 1, "{r}");
    let kfs = d.strip("Mix")["lanes"]["volume"].as_array().unwrap().clone();
    assert!(kfs.len() >= 3, "{kfs:?}");
    // the return starts where the control was let go: the release time holds the released value
    let at = kfs.iter().find(|k| k[0].as_i64() == Some(released)).unwrap_or_else(|| panic!("no keyframe at the release: {kfs:?}"));
    assert!((at[1].as_f64().unwrap() - held).abs() < 1e-6, "{at:?} vs {held}");
}

/// A click on a strip's pan readout enters its edit with the value selected, so a typed value replaces it rather than
/// following it (30 then 7 would read 307 and hold at the range's end).
#[test]
fn a_clicked_pan_readout_takes_the_typed_value_in_place_of_its_own() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Audio"}));
    d.exec("mixer.setStrip", json!({"strip": "A1", "pan": 30.0}));
    d.frames(3);
    d.ok("ui.click", json!({"id": "mixer.A1.panValue"}));
    d.ok("ui.type", json!({"text": "7"}));
    d.ok("ui.key", json!({"key": "Enter"}));
    d.frames(2);
    assert_eq!(d.strip("A1")["pan"].as_f64(), Some(7.0));
}

/// A track's automation line edits that track, even one named like another strip ("Mix"): a
/// dragged keyframe moves in time, a dragged segment moves both its keyframes and adds none at the
/// playhead, and its menu's Delete removes the clicked track's keyframe.
#[test]
fn track_keyframe_line_edits_reach_the_track_they_are_on() {
    use filmcraft_project::mixer::LANE_VOLUME;
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Audio"}));
    d.frames(3);
    d.exec("mixer.setStrip", json!({"strip": "A2", "name": "Mix"}));
    let sec = |s: f64| filmcraft_time::Tick::from_seconds_f64(s).0;
    for (strip, t) in [("A2", 1.0), ("A2", 3.0), ("Mix", 1.0), ("Mix", 3.0)] {
        d.exec("mixer.setKeyframe", json!({"strip": strip, "time": sec(t), "value": -10.0}));
    }
    d.exec("playhead.set", json!({"seconds": 6.0}));
    d.click("timeline.track.A2.keyframes");
    d.click("timeline.track.A2.keyframes.volume");
    let keys = |d: &mut Driver, strip: &str| -> Vec<(i64, f64)> {
        let s = &d.harness.state().session;
        let seq = s.active_sequence().unwrap();
        let tr = match strip {
            "Mix" => seq.master_strip(),
            _ => seq.audio_tracks[1].clone(),
        };
        tr.lane_keyframes(LANE_VOLUME).iter().map(|k| (k.time.0, k.value.as_f64().unwrap())).collect()
    };
    let master = keys(&mut d, "Mix");

    // the keyframe at 3 s dragged right
    d.drag_frames_by("timeline.track.A2.lane.kf.1", egui::vec2(40.0, 0.0), 5, |_, _| {});
    let a2 = keys(&mut d, "A2");
    assert_eq!(a2.len(), 2, "{a2:?}");
    assert!(a2[1].0 > sec(3.0), "the keyframe moved later: {a2:?}");
    assert_eq!(keys(&mut d, "Mix"), master, "the master strip is untouched");

    // the segment between them dragged up: both keyframes rise, none is added at the playhead
    let (k0, k1) = (d.element("timeline.track.A2.lane.kf.0").unwrap(), d.element("timeline.track.A2.lane.kf.1").unwrap());
    let middle = egui::pos2((k0[0] + k0[2] / 2.0 + k1[0] + k1[2] / 2.0) / 2.0, k0[1] + k0[3] / 2.0);
    let push = |d: &mut Driver, e: egui::Event| {
        d.harness.input_mut().events.push(e);
        d.frames(1);
    };
    let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
    push(&mut d, egui::Event::PointerMoved(middle));
    push(&mut d, button(middle, true));
    for step in 1..=5 {
        push(&mut d, egui::Event::PointerMoved(middle - egui::vec2(0.0, 4.0 * step as f32)));
    }
    push(&mut d, button(middle - egui::vec2(0.0, 20.0), false));
    d.frames(2);
    let after = keys(&mut d, "A2");
    assert_eq!(after.len(), 2, "no keyframe added at the playhead: {after:?}");
    assert!(after[0].1 > a2[0].1 && after[1].1 > a2[1].1, "both ends rose: {a2:?} -> {after:?}");
    assert_eq!(keys(&mut d, "Mix"), master);

    // Delete from the keyframe's menu removes the A2 keyframe, not the master's
    d.ok("ui.click", json!({"id": "timeline.track.A2.lane.kf.0", "button": "right"}));
    d.frames(2);
    d.click("timeline.track.A2.lane.kf.0.delete");
    d.frames(2);
    assert_eq!(keys(&mut d, "A2").len(), 1, "the A2 keyframe is gone");
    assert_eq!(keys(&mut d, "Mix"), master, "the master strip is untouched");
}

/// Escape during a fader drag in a Touch automation pass takes the touch back: the pass writes no
/// keyframes for it when it stops.
#[test]
fn escape_during_a_fader_drag_in_a_touch_pass_records_nothing() {
    use filmcraft_project::mixer::LANE_VOLUME;
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Audio"}));
    d.frames(3);
    d.exec("mixer.setStrip", json!({"strip": "A1", "mode": "Touch"}));
    d.exec("playhead.set", json!({"seconds": 1.0}));
    d.exec("mixer.recordStart", json!({}));
    let r = d.element("mixer.A1.fader").expect("the A1 fader");
    let from = egui::pos2(r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
    let to = from - egui::vec2(0.0, 60.0);
    let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
    for (i, event) in [egui::Event::PointerMoved(from), button(from, true), egui::Event::PointerMoved(to)].into_iter().enumerate() {
        d.exec("playhead.set", json!({"seconds": 1.0 + 0.1 * i as f64}));
        d.harness.input_mut().events.push(event);
        d.frames(1);
    }
    let recording = |d: &mut Driver| d.harness.state().session.mixrec.gestures.iter().any(|g| g.lane == LANE_VOLUME);
    assert!(recording(&mut d), "the drag records in the pass before Escape");
    for event in
        [egui::Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() }, button(to, false)]
    {
        d.harness.input_mut().events.push(event);
        d.frames(1);
    }
    d.frames(3);
    assert!(!recording(&mut d), "Escape drops the touch's samples");
    d.exec("playhead.set", json!({"seconds": 3.0}));
    d.exec("mixer.recordStop", json!({}));
    let session = &d.harness.state().session;
    let keys = session.active_sequence().unwrap().audio_tracks[0].lane_keyframes(LANE_VOLUME);
    assert!(keys.is_empty(), "the cancelled drag wrote no automation: {keys:?}");
}

/// The effect and send slots say what they hold: a bypassed effect's slot names why it reads faint, a slot past the
/// first empty one offers nothing to add, a pre-fader send's slot says "pre", and New Submix in an empty send slot adds
/// a submix and sends to it.
#[test]
fn effect_and_send_slots_show_their_state_and_new_submix_sends_to_a_new_submix() {
    let bypassed = |d: &mut Driver| {
        d.harness.query_all(egui_kittest::kittest::by().predicate(|node| node.description().is_some_and(|text| text.contains("Bypassed")))).count()
    };
    let label = |d: &mut Driver, id: &str| {
        let elements = d.ok("ui.elements", json!({"prefix": id}));
        elements.as_array().unwrap().iter().find(|e| e["id"] == id).and_then(|e| e["label"].as_str()).unwrap_or_default().to_owned()
    };
    let mut d = Driver::demo();
    d.exec("mixer.addInsert", json!({"strip": "A1", "effect": "dynamics"}));
    d.ok("ui.set", json!({"workspace": "Audio"}));
    d.frames(3);
    d.click("mixer.showEffects");
    assert_eq!(bypassed(&mut d), 0, "an effect in use is not called bypassed");
    d.exec("mixer.setInsert", json!({"strip": "A1", "slot": 0, "enabled": false}));
    d.frames(2);
    assert_eq!(bypassed(&mut d), 1, "the bypassed effect's slot says so");

    // The rack scrolls independently of the fader. Keep the pointer over its viewport.
    // Only the first empty slot is actionable; later slots cannot create gaps.
    assert!(d.find_element("mixer.A1.fx.1").is_some());
    assert!(d.find_element("mixer.A1.fx.2").is_none());

    d.exec("mixer.addSubmix", json!({"name": "Reverb"}));
    d.exec("mixer.addSend", json!({"strip": "A1", "target": "S1", "preFader": true}));
    d.frames(2);
    d.scroll_rack_to("mixer.A1.slotRack", "mixer.A1.send.1");
    assert!(label(&mut d, "mixer.A1.send.0").starts_with("pre "), "{}", label(&mut d, "mixer.A1.send.0"));
    let submixes = d.harness.state().session.active_sequence().unwrap().submix_tracks.len();
    d.click("mixer.A1.send.1");
    d.click("mixer.A1.send.1.newSubmix");
    d.frames(2);
    let seq = d.harness.state().session.active_sequence().unwrap();
    assert_eq!(seq.submix_tracks.len(), submixes + 1, "New Submix adds a submix");
    assert_eq!(seq.audio_tracks[0].mixer.sends.len(), 2, "and sends to it");
    // Slot 2 is next, and the later empty send is unavailable.
    assert!(d.find_element("mixer.A1.send.2").is_some());
    assert!(d.find_element("mixer.A1.send.3").is_none());
}
