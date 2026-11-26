//! Control-channel input: modified clicks and the app's `ui.drag` adapter, in the interactive and
//! the control-only modes.

use std::sync::{
    Arc,
    mpsc::{Sender, channel},
};

use crate::support::demo_session;
use egui::{Modifiers, Pos2, pos2, vec2};
use egui_kittest::Harness;
use filmcraft_ui_egui::{FilmcraftApp, control::ControlRequest};
use serde_json::{Value, json};

struct Driver {
    h: Harness<'static, FilmcraftApp>,
    tx: Sender<ControlRequest>,
}

impl Driver {
    fn new(isolated: bool) -> Self {
        let session = demo_session();
        let (tx, rx) = channel();
        let app = FilmcraftApp::new(session, &egui::Context::default());
        let app = if isolated { app.with_control_input_only(rx) } else { app.with_control(rx) };
        let mut driver = Self {
            h: Harness::builder().with_size(vec2(1400.0, 900.0)).build_eframe(move |cc| {
                filmcraft_ui_egui::framework::install_headless(&cc.egui_ctx);
                app
            }),
            tx,
        };
        driver.frames(4, true);
        driver
    }

    fn frames(&mut self, count: usize, native_focused: bool) {
        for _ in 0..count {
            // The backend's focus state; the harness runs the app's raw_input_hook on this input
            // once per step, as eframe does.
            let raw = self.h.input_mut();
            raw.focused = native_focused;
            if let Some(viewport) = raw.viewports.get_mut(&egui::ViewportId::ROOT) {
                viewport.focused = Some(native_focused);
            }
            self.h.step();
            assert!(self.h.state().ui_error.is_none());
        }
    }

    /// Sends a request and runs frames until its reply, which it returns whole.
    fn call(&mut self, method: &str, params: Value, native_focused: bool) -> Value {
        let (request, reply) = ControlRequest::new(method, params);
        self.tx.send(request).unwrap();
        for _ in 0..60 {
            self.frames(1, native_focused);
            if let Ok(result) = reply.try_recv() {
                return result;
            }
        }
        panic!("no control reply to {method}");
    }

    fn ok(&mut self, method: &str, params: Value, native_focused: bool) -> Value {
        let result = self.call(method, params, native_focused);
        assert_eq!(result["ok"], true, "{result}");
        self.frames(2, native_focused);
        result["result"].clone()
    }

    /// The screen point of the first V1 clip's body, with the sequence fitted to the Timeline.
    fn first_clip_point(&mut self) -> Pos2 {
        self.ok("ui.set", json!({"timeline":{"fit":true}}), false);
        self.frames(30, false);
        let clip = self.h.state().session.active_sequence().unwrap().video_tracks[0].items[0].id;
        let at = self.ok("ui.timeline.locate", json!({"clip": clip.0}), false);
        pos2(at["x"].as_f64().unwrap() as f32, at["y"].as_f64().unwrap() as f32)
    }
}

#[test]
fn modified_control_click_adds_to_timeline_selection() {
    for isolated in [true, false] {
        let mut d = Driver::new(isolated);
        d.ok("ui.set", json!({"timeline":{"fit":true}}), false);
        d.frames(30, false);
        let seq = d.h.state().session.active_sequence().unwrap();
        let first = seq.video_tracks[0].items[0].id;
        let second = seq.video_tracks[0].items[1].id;
        let project = d.h.state().session.project.clone();
        d.ok("engine.execute", json!({"command":"timeline.select","params":{"clips":[first.0]}}), false);
        let position = d.ok("ui.timeline.locate", json!({"clip":second.0}), false);
        d.ok("ui.click", json!({"x":position["x"],"y":position["y"],"shift":true}), false);
        assert!(d.h.state().session.state.selection.contains(&first), "Shift-click must retain the first selected clip (isolated={isolated})");
        assert!(d.h.state().session.state.selection.contains(&second));
        assert!(Arc::ptr_eq(&d.h.state().session.project, &project));
        assert!(!d.h.state().playback.playing);
        assert_eq!(d.h.ctx.input(|input| input.modifiers), Modifiers::NONE);
    }
}

/// `ui.drag` holds its modifiers from the press through every move and the release, then lets
/// them go: a modified drag edits as the user's Shift-drag does and leaves no key held behind.
#[test]
fn modified_control_drag_keeps_shift_until_release_and_clears_it_afterward() {
    let mut d = Driver::new(true);
    let from = d.first_clip_point();
    let (request, reply) = ControlRequest::new("ui.drag", json!({"from":{"x":from.x,"y":from.y},"to":{"x":from.x + 40.0,"y":from.y},"steps":4,"shift":true}));
    d.tx.send(request).unwrap();
    let mut held_frames = 0;
    let mut answered = false;
    for _ in 0..60 {
        d.frames(1, false);
        if d.h.ctx.input(|input| input.pointer.any_down() || input.pointer.any_released()) {
            held_frames += 1;
            assert!(d.h.ctx.input(|input| input.modifiers.shift), "the synthetic gesture owns Shift throughout press, movement and release");
        }
        if let Ok(result) = reply.try_recv() {
            assert_eq!(result["ok"], true, "{result}");
            answered = true;
            break;
        }
    }
    assert!(answered, "the drag was answered");
    assert!(held_frames >= 4, "the button was down for the moves: {held_frames} frames");
    d.frames(3, false);
    assert_eq!(d.h.ctx.input(|input| input.modifiers), Modifiers::NONE);
}

/// The `steps` of `ui.drag` are the app's hostile-input boundary: a value over the bound, or one
/// that is no count, is refused before anything is queued, so no press, move or modifier of it
/// reaches a pass.
#[test]
fn drag_steps_above_limit_are_rejected() {
    let mut d = Driver::new(true);
    for steps in [json!(1025), json!(u64::MAX), json!(-1), json!(1.5), json!("2")] {
        let reply = d.call("ui.drag", json!({"from":{"x":300,"y":200},"to":{"x":360,"y":220},"steps":steps,"shift":true}), false);
        assert_eq!(reply["ok"], false, "steps {steps}: {reply}");
        assert!(reply["error"].as_str().is_some_and(|e| e.contains("steps")), "the error names `steps`: {reply}");
        for _ in 0..4 {
            d.frames(1, false);
            assert!(!d.h.ctx.input(|input| input.pointer.any_pressed() || input.pointer.any_down()), "a refused drag queues no press (steps {steps})");
            assert_eq!(d.h.ctx.input(|input| input.modifiers), Modifiers::NONE, "a refused drag holds no modifier (steps {steps})");
        }
        assert!(craft::ui::runtime::windows::WindowHost::of(&d.h.ctx).injected_idle(), "nothing of the refused drag is queued (steps {steps})");
    }
}

/// `ui.drag`'s sequence: a press at `from`, moves that only approach `to` and end on it, then the
/// release there. A missing or null `steps` is the default, which moves through more points than
/// the two-step least a smaller count is raised to.
#[test]
fn valid_drag_steps_preserve_defaults_endpoints_and_release() {
    // DIAG: the framework's rerun log (`craft_ui::rerun`) names each pass that asks for a discard and the
    // site that asked, for this test's thread only.
    struct RerunLog;
    impl log::Log for RerunLog {
        fn enabled(&self, metadata: &log::Metadata) -> bool {
            metadata.target() == "craft_ui::rerun" && std::thread::current().name().is_some_and(|name| name.contains("valid_drag_steps"))
        }
        fn log(&self, record: &log::Record) {
            static TRACED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            if self.enabled(record.metadata()) {
                let text = record.args().to_string();
                let tail: String = text.chars().rev().take(240).collect::<Vec<_>>().into_iter().rev().collect();
                eprintln!("DIAG valid_drag_steps_preserve_defaults_endpoints_and_release: rerun log tail: {tail}");
                if text.starts_with("a kept transcript changed") && TRACED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 2 {
                    let trace = std::backtrace::Backtrace::force_capture().to_string();
                    for line in trace.lines().filter(|line| line.contains("filmcraft") || line.contains("craft_")).take(60) {
                        eprintln!("DIAG valid_drag_steps_preserve_defaults_endpoints_and_release: trace: {}", line.trim());
                    }
                }
            }
        }
        fn flush(&self) {}
    }
    static RERUN_LOG: RerunLog = RerunLog;
    if log::set_logger(&RERUN_LOG).is_ok() {
        log::set_max_level(log::LevelFilter::Debug);
    } else {
        eprintln!("DIAG valid_drag_steps_preserve_defaults_endpoints_and_release: another logger is installed");
    }
    let (from, to) = (pos2(300.0, 200.0), pos2(380.0, 240.0));
    let mut moved_through = Vec::new();
    for (steps, at_most) in [(None, 12), (Some(Value::Null), 12), (Some(json!(1)), 2)] {
        let mut d = Driver::new(true);
        let mut params = json!({"from":{"x":from.x,"y":from.y},"to":{"x":to.x,"y":to.y}});
        if let Some(steps) = &steps {
            params["steps"] = steps.clone();
        }
        let (request, reply) = ControlRequest::new("ui.drag", params);
        d.tx.send(request).unwrap();
        // what each frame saw: pressed, released, where the pointer was
        let mut seen = Vec::new();
        let mut answered = false;
        for _ in 0..60 {
            d.frames(1, false);
            seen.push(d.h.ctx.input(|input| (input.pointer.primary_pressed(), input.pointer.primary_released(), input.pointer.latest_pos())));
            eprintln!(
                "DIAG valid_drag_steps_preserve_defaults_endpoints_and_release: steps {steps:?} frame {} pass {} saw {:?} down {} idle {} passes {}",
                d.h.ctx.cumulative_frame_nr(),
                d.h.ctx.cumulative_pass_nr(),
                seen.last(),
                d.h.ctx.input(|input| input.pointer.primary_down()),
                craft::ui::runtime::windows::WindowHost::of(&d.h.ctx).injected_idle(),
                d.h.output().platform_output.num_completed_passes
            );
            if let Ok(result) = reply.try_recv() {
                assert_eq!(result["ok"], true, "{result}");
                answered = true;
                break;
            }
        }
        assert!(answered, "the drag was answered (steps {steps:?})");
        let press = seen.iter().position(|s| s.0).expect("the drag pressed");
        let release = seen.iter().position(|s| s.1).expect("the drag released");
        assert!(press < release, "the press comes before the release (steps {steps:?})");
        assert_eq!(seen[press].2, Some(from), "pressed at `from` (steps {steps:?})");
        assert_eq!(seen[release].2, Some(to), "released at `to` (steps {steps:?})");
        let mut held: Vec<Pos2> = seen[press + 1..=release].iter().filter_map(|s| s.2).collect();
        held.dedup();
        assert!(held.windows(2).all(|pair| pair[1].distance(to) <= pair[0].distance(to)), "every move approaches `to`: {held:?}");
        assert!(held.len() <= at_most, "no more moves than the steps asked for: {held:?} (steps {steps:?})");
        moved_through.push(held.len());
    }
    assert!(moved_through[0] > moved_through[2], "the default drag moves through more points than a two-step one: {moved_through:?}");
}
