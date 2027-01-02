//! The Source and Program monitors' time strips, both on screen: each keeps a view of its own.

use crate::support::{Drive, builder, demo_session, driver, launch, start, step_repaint};
use serde_json::json;

driver!(Driver);

impl Driver {
    /// The demo in a window `width` points wide, with a clip in the Source monitor beside the Program monitor.
    fn both_monitors(width: f32) -> Self {
        let (harness, tx) = launch(demo_session(), builder().with_size(egui::vec2(width, 980.0)));
        let mut d = start(Driver { harness, tx });
        let project = &d.harness.state().session.project;
        let clip = project.items.values().find(|item| item.as_media().is_some()).expect("the demo has a media clip").id.0;
        d.exec("source.open", json!({"item": clip}));
        d.ok("ui.panel.show", json!({"panel": "Source"}));
        d.frames(8);
        assert!(d.has("source.scrubBar") && d.has("program.scrubBar"), "both strips show");
        d
    }

    /// The shares of `length` that presses at three places along `monitor`'s strip send its playhead to.
    fn pressed(&mut self, monitor: &str, length: f64) -> [f64; 3] {
        let shares = [0.1, 0.5, 0.9].map(|fx| {
            self.ok("ui.click", json!({"id": format!("{monitor}.scrubBar"), "fx": fx}));
            self.frames(2);
            let session = &self.harness.state().session;
            let time = if monitor == "source" { session.state.source_playhead } else { session.playhead() };
            time.0 as f64 / length
        });
        let ui = &self.harness.state().ui;
        assert_eq!((ui.source.time_zoom, ui.program.time_zoom), (None, None), "the strips stay fitted");
        shares
    }

    /// Why the next frames end still asking egui to run their pass again.
    fn reruns(&mut self) -> Vec<String> {
        let mut asked = Vec::new();
        for _ in 0..4 {
            step_repaint(&mut self.harness);
            let output = self.harness.output();
            asked.extend(output.platform_output.request_discard_reasons.iter().map(|cause| cause.reason.to_string()));
        }
        asked
    }

    /// Scrubs along `monitor`'s strip. Counts the frames that ran more than one pass.
    fn scrubbed_twice(&mut self, monitor: &str) -> usize {
        let [x, y, w, h] = self.element(&format!("{monitor}.scrubBar")).expect("the strip shows");
        let at = |share: f32| egui::pos2(x + w * share, y + h / 2.0);
        let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
        let mut frame = |event| {
            self.harness.input_mut().events.push(event);
            step_repaint(&mut self.harness);
            self.harness.output().platform_output.num_completed_passes > 1
        };
        frame(egui::Event::PointerMoved(at(0.2)));
        frame(button(at(0.2), true));
        let twice = (1..=10).filter(|n| frame(egui::Event::PointerMoved(at(0.2 + 0.05 * *n as f32)))).count();
        frame(button(at(0.7), false));
        twice
    }
}

/// Both strips settle at any width of the window, so no frame runs its pass again. The strips once bound their views to
/// the same stack slot, which a binding's read record takes for one value: the Program strip corrected its fit in every
/// pass, that read as an edit of the Source strip's view, and egui drew its discard warning over the menu bar.
#[test]
fn a_source_clip_beside_the_program_monitor_settles() {
    for width in [1420.0, 1600.0, 1781.0] {
        assert_eq!(Driver::both_monitors(width).reruns(), Vec::<String>::new(), "at {width} points");
    }
}

/// A scrub along one strip moves its own playhead only: a strip that bound a local for it reran the pass for the other.
#[test]
fn a_scrub_along_one_strip_runs_each_pass_once() {
    let mut d = Driver::both_monitors(1600.0);
    for monitor in ["source", "program"] {
        assert_eq!(d.scrubbed_twice(monitor), 0, "{monitor}");
    }
}

/// The strips settle zoomed in too, and each keeps its own zoom.
#[test]
fn zoomed_strips_settle_and_keep_their_own_views() {
    let mut d = Driver::both_monitors(1600.0);
    d.harness.state_mut().ui.source.time_zoom = Some([0.0, 0.3]);
    d.harness.state_mut().ui.program.time_zoom = Some([0.7, 1.0]);
    d.frames(4);
    assert_eq!(d.reruns(), Vec::<String>::new());
    let ui = &d.harness.state().ui;
    for (name, zoom, [a, b]) in [("source", ui.source.time_zoom, [0.0, 0.3]), ("program", ui.program.time_zoom, [0.7, 1.0])] {
        let [from, to] = zoom.unwrap_or_else(|| panic!("the {name} strip is still zoomed"));
        assert!((from - a).abs() < 0.01 && (to - b).abs() < 0.01, "{name}: {from}..{to}");
    }

    // back at the fit, each strip shows its whole span again
    d.harness.state_mut().ui.source.time_zoom = None;
    d.harness.state_mut().ui.program.time_zoom = None;
    d.frames(4);
    assert_eq!(d.reruns(), Vec::<String>::new());
    let ui = &d.harness.state().ui;
    assert_eq!((ui.source.time_zoom, ui.program.time_zoom), (None, None));
}

/// A fitted strip follows its content: whatever the length of the sequence or of the clip in the Source monitor, and
/// whatever the width of the window, a press at one place along the strip goes to one share of the length.
#[test]
fn fitted_strips_follow_a_new_length() {
    let mut d = Driver::both_monitors(1600.0);
    let length = |d: &mut Driver| d.exec("sequence.inspect", json!({}))["duration"].as_f64().expect("the sequence has a length");
    // the strip leaves some room at both ends, so a press lands near its place along the strip, not on it
    let same = |shares: [f64; 3], of: [f64; 3], tolerance: f64, what: &str| {
        assert!(shares.iter().zip(of).all(|(a, b)| (a - b).abs() < tolerance), "{what}: presses went to {shares:?}, not {of:?}");
    };
    let before = length(&mut d);
    let program = d.pressed("program", before);
    same(program, [0.1, 0.5, 0.9], 0.05, "program");

    // a clip far past the end makes the sequence longer, and undoing it makes it short again
    d.exec("playhead.set", json!({"time": (before * 2.0) as i64}));
    d.exec("source.overwrite", json!({}));
    d.frames(2);
    let longer = length(&mut d);
    assert!(longer > before * 2.0, "{before} to {longer}");
    same(d.pressed("program", longer), program, 0.01, "a longer sequence");
    d.exec("edit.undo", json!({}));
    d.frames(2);
    assert_eq!(length(&mut d), before);
    same(d.pressed("program", before), program, 0.01, "the short sequence again");

    // clips of other lengths in the Source monitor, longer and then shorter
    let project = d.app().session.project.clone();
    let mut clips: Vec<(i64, u64)> = project.items.values().filter_map(|i| i.as_media().map(|m| (m.duration().0, i.id.0))).filter(|(l, _)| *l > 0).collect();
    clips.sort_unstable();
    clips.dedup_by_key(|(l, _)| *l);
    assert!(clips.len() > 1, "the demo has clips of several lengths: {clips:?}");
    for (length, clip) in clips.iter().chain(clips.iter().rev()) {
        d.exec("source.open", json!({"item": clip}));
        d.frames(2);
        same(d.pressed("source", *length as f64), program, 0.03, &format!("a source clip of {length} ticks"));
    }

    // another width, where the same room is a larger share of the strip
    d.harness.set_size(egui::vec2(1300.0, 980.0));
    d.frames(3);
    same(d.pressed("program", before), program, 0.03, "a narrower window");
    assert_eq!(d.reruns(), Vec::<String>::new());
}
