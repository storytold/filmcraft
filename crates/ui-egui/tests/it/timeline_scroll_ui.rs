//! Headless UI tests of the Timeline's view: the frame requests of the continuous thumbnails and
//! the reveal of a playhead that a Home or End key leaves where it was.

use crate::support::{Drive, builder, demo_session, driver, f32x4, launch, start};
use serde_json::{Value, json};

driver!(Driver);

impl Driver {
    fn demo() -> Self {
        let (harness, tx) = launch(demo_session(), builder());
        start(Driver { harness, tx })
    }

    fn rect(&mut self, id: &str) -> [f32; 4] {
        f32x4(self.expect_rect(id))
    }

    /// (time at the left edge, zoom) of the view.
    fn view(&mut self) -> (f64, f64) {
        let v = &self.app().ui.timeline.time;
        (v.start.seconds(), v.points_per_second)
    }

    /// Put the view at `start` seconds and `pps` points a second, and let it settle.
    fn set_view(&mut self, start: f64, pps: f64) {
        let v = &mut self.app().ui.timeline.time;
        v.start = filmcraft_time::Tick::from_seconds_f64(start);
        v.points_per_second = pps;
        self.frames(3);
    }
}

fn none() -> Value {
    json!({})
}

/// Show Video Thumbnails ▸ Continuous asks for frames across each video clip, not only its head;
/// `ui.set` switches the mode (and Off) and refuses an unknown one.
#[test]
fn continuous_video_thumbnails_ask_for_frames_across_each_clip() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"timeline": {"thumbnails": "head"}}));
    d.set_view(0.0, 50.0);
    d.frames(10);
    let head = d.app().frames.stats().request_misses;
    d.ok("ui.set", json!({"timeline": {"thumbnails": "continuous"}}));
    d.frames(3);
    let continuous = d.app().frames.stats().request_misses;
    assert!(continuous >= head + 5, "continuous thumbnails queued {} more frames", continuous - head);
    let tl = d.ok("ui.inspect", none())["ui"]["timeline"].clone();
    assert_eq!((tl["show_thumbnails"].clone(), tl["thumbnail_mode"].clone()), (json!(true), json!("Continuous")));
    d.ok("ui.set", json!({"timeline": {"thumbnails": "off"}}));
    assert!(!d.app().ui.timeline.show_thumbnails);
    let v = d.call("ui.set", json!({"timeline": {"thumbnails": "filmstrip"}}));
    assert_eq!(v["ok"], json!(false), "{v}");
    assert!(!d.app().ui.timeline.show_thumbnails);
}

/// The jump reveal of the view fires only when the playhead changed; Home or End with the
/// playhead already at the end point still reveals it, and later manual scrolling does not turn
/// into following.
#[test]
fn repeated_home_and_end_keys_reveal_a_playhead_already_at_the_endpoint() {
    let mut d = Driver::demo();
    let project = d.app().session.project.clone();
    let undo = d.app().session.history.undo.len();
    for (command, key, manual_scroll) in [("playhead.start", "Home", 5.0), ("playhead.end", "End", 0.0)] {
        d.menu_command(command, json!({}));
        d.frames(3);
        let playhead = d.app().session.playhead();
        d.set_view(manual_scroll, 400.0);
        assert_eq!(d.view().0, manual_scroll, "manual browsing is allowed while stopped");
        d.ok("ui.key", json!({"key": key}));
        d.frames(3);
        let (scroll, pps) = d.view();
        let x = (playhead.seconds() - scroll) * pps;
        let width = f64::from(d.rect("timeline.tracks")[2]);
        assert!((0.0..=width).contains(&x), "{key} reveals an unchanged playhead: x={x}, width={width}, scroll={scroll}");
        assert_eq!(d.app().session.playhead(), playhead);
        assert!(std::sync::Arc::ptr_eq(&project, &d.app().session.project));
        assert_eq!(d.app().session.history.undo.len(), undo);
        // An explicit navigation must not turn later manual browsing into continuous following.
        d.set_view(manual_scroll, 400.0);
        assert_eq!(d.view().0, manual_scroll);
    }
}
