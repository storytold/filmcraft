//! #1420: a monitor's Playback and Paused Resolution render its frame at that fraction of the frame size, whatever the
//! size of the monitor on screen (the monitor scales the picture to fit). The frame used to be capped at the monitor's
//! on-screen size, so on a small monitor Full, 1/2 and often 1/4 all rendered the same frame.

use crate::support::{Drive, Launch, demo_footage, driver};
use filmcraft_ui_egui::FilmcraftApp;
use filmcraft_ui_egui::frames::FrameKey;
use serde_json::json;

driver!(Driver);

impl Driver {
    /// The size in pixels of the frame a monitor shows once `shown` picks one at `scale` (scale x 1000, as in the key).
    fn shown_size(&mut self, scale: u32, shown: impl Fn(&FilmcraftApp) -> Option<FrameKey>) -> (usize, usize) {
        for _ in 0..2000 {
            // Playback waits for its first frames however long they take: past its usual wait, a machine that
            // renders Full slower than real time could reach the end of the sequence without showing one.
            if let Some(since) = &mut self.harness.state_mut().playback.preroll {
                *since = -1.0;
            }
            self.frames(1);
            let app = self.harness.state();
            if let Some(k) = shown(app)
                && k.size == scale
                && let Some(f) = app.frames.get(&k)
            {
                return (f.w, f.h);
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let now = shown(self.harness.state());
        panic!("the monitor never showed a frame at scale {scale}: it shows {now:?}");
    }

    fn program_size(&mut self, scale: u32) -> (usize, usize) {
        self.shown_size(scale, FilmcraftApp::program_picture)
    }

    /// The on-screen width of a monitor's picture area.
    fn picture_width(&mut self, id: &str) -> f64 {
        self.element_rect(id).unwrap_or_else(|| panic!("no element {id}"))[2]
    }
}

#[test]
fn paused_resolution_sets_the_rendered_frame_size() {
    let mut d = Driver::demo();
    let (w, h) = {
        let s = d.harness.state().session.active_sequence().unwrap();
        (s.settings.width as usize, s.settings.height as usize)
    };
    // the monitor is far narrower than the sequence: Full is not what fits on screen
    let shown_w = d.picture_width("program.picture");
    assert!(shown_w < w as f64 / 2.0, "the monitor shows the picture smaller than 1/2: {shown_w} for {w} px");

    d.ok("ui.menu.invoke", json!({"id": "view.pausedRes.full", "params": {"monitor": "program"}}));
    assert_eq!(d.program_size(1000), (w, h), "Full renders the sequence's frame size");
    d.ok("ui.menu.invoke", json!({"id": "view.pausedRes.half", "params": {"monitor": "program"}}));
    assert_eq!(d.program_size(500), (w / 2, h / 2), "1/2 renders half the width and height");
    d.ok("ui.menu.invoke", json!({"id": "view.pausedRes.quarter", "params": {"monitor": "program"}}));
    assert_eq!(d.program_size(250), (w / 4, h / 4), "1/4 renders a quarter of the width and height");
}

#[test]
fn playback_resolution_sets_the_frame_size_while_playing() {
    let mut d = Driver::demo();
    let w = d.harness.state().session.active_sequence().unwrap().settings.width as usize;
    d.ok("ui.menu.invoke", json!({"id": "view.pausedRes.quarter", "params": {"monitor": "program"}}));
    d.ok("ui.menu.invoke", json!({"id": "view.playbackRes.full", "params": {"monitor": "program"}}));
    d.ok("ui.menu.invoke", json!({"id": "playback.toggle", "params": {"monitor": "program"}}));
    assert!(d.harness.state().playback.playing, "the Program monitor plays");
    let (playing_w, _) = d.program_size(1000);
    d.ok("ui.menu.invoke", json!({"id": "playback.toggle", "params": {"monitor": "program"}}));
    assert!(!d.harness.state().playback.playing);
    let (paused_w, _) = d.program_size(250);
    assert_eq!(playing_w, w, "playing at Full renders the sequence's width, wider than the monitor shows it");
    assert!(paused_w < playing_w, "pausing goes back to the Paused Resolution: {paused_w} vs {playing_w}");
}

#[test]
fn the_source_monitor_follows_its_paused_resolution_too() {
    let mut d = Driver::demo();
    let (_, items) = demo_footage(d.harness.state());
    let clip = *items.first().expect("demo footage");
    d.exec("source.open", json!({"item": clip}));
    d.frames(4);
    let source = |app: &FilmcraftApp| app.texture_key("monitor-source");
    d.ok("ui.menu.invoke", json!({"id": "view.pausedRes.full", "params": {"monitor": "source"}}));
    let (full_w, full_h) = d.shown_size(1000, source);
    let shown_w = d.picture_width("source.picture");
    d.ok("ui.menu.invoke", json!({"id": "view.pausedRes.half", "params": {"monitor": "source"}}));
    let (half_w, half_h) = d.shown_size(500, source);
    assert!(full_w as f64 > shown_w, "Full renders more pixels than the monitor shows: {full_w} vs {shown_w}");
    assert_eq!((half_w, half_h), (full_w / 2, full_h / 2), "1/2 renders half of Full's width and height");
}

#[test]
fn cpu_performance_auto_refines_on_pause_and_keeps_manual_resolution() {
    use craft_preview_policy::Mode;
    use filmcraft_ui_egui::state::PlaybackRes;
    let mut d = Driver::demo();
    let w = d.harness.state().session.active_sequence().unwrap().settings.width as usize;
    let monitor = &mut d.harness.state_mut().ui.program;
    monitor.cpu_preview = Mode::Performance;
    monitor.res = PlaybackRes::Auto;
    monitor.paused_res = PlaybackRes::Full;
    d.ok("ui.menu.invoke", json!({"id": "playback.toggle", "params": {"monitor": "program"}}));
    let limit = Mode::Performance.scale_limit(true, true, false);
    let playing_w = d.program_size(250).0;
    assert!(playing_w < w, "Performance first plays smaller than the paused scale");
    assert_eq!(playing_w, (w as f64 * limit) as usize, "playing renders at the policy's scale limit, no smaller");
    d.ok("ui.menu.invoke", json!({"id": "playback.toggle", "params": {"monitor": "program"}}));
    assert_eq!(d.program_size(1000).0, w);
    d.harness.state_mut().ui.program.res = PlaybackRes::Half;
    d.ok("ui.menu.invoke", json!({"id": "playback.toggle", "params": {"monitor": "program"}}));
    assert_eq!(d.program_size(500).0, w / 2);
    d.ok("ui.menu.invoke", json!({"id": "playback.toggle", "params": {"monitor": "program"}}));

    d.ok("ui.menu.invoke", json!({"id": "view.pausedRes.half", "params": {"monitor": "program"}}));
    assert_eq!(d.program_size(500).0, w / 2);
    d.ok("ui.menu.invoke", json!({"id": "view.playbackRes.auto", "params": {"monitor": "program"}}));
    d.ok("ui.menu.invoke", json!({"id": "view.highQualityPlayback", "params": {"monitor": "program", "enabled": true}}));
    assert_eq!(d.harness.state().ui.program.res, PlaybackRes::Auto);
    d.ok("ui.menu.invoke", json!({"id": "playback.toggle", "params": {"monitor": "program"}}));
    assert_eq!(d.program_size(1000).0, w, "High Quality Playback overrides Performance Auto");
    assert_eq!(d.harness.state().ui.program.res, PlaybackRes::Auto);
}
