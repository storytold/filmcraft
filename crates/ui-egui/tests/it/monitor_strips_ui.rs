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
