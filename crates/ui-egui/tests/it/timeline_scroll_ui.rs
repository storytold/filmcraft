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
        d.exec(command, json!({}));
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

fn wheel(d: &mut Driver, target: &str, delta: egui::Vec2, modifiers: egui::Modifiers) {
    let [x, y, w, h] = d.rect(target);
    let pos = egui::pos2(x + w / 2., y + h / 2.);
    d.harness.input_mut().events.push(egui::Event::PointerMoved(pos));
    d.frames(1);
    d.harness.input_mut().events.push(egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta,
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Unknown,
        modifiers,
    });
    d.frames(5);
}

#[test]
fn shift_wheel_resizes_only_the_hovered_header_kind() {
    let mut d = Driver::demo();
    let heights = |d: &mut Driver| (d.app().ui.timeline.video_track_h, d.app().ui.timeline.audio_track_h);
    d.set_view(1., 160.);
    let original = heights(&mut d);
    let view = d.view();
    wheel(&mut d, "timeline.track.V1.target", egui::vec2(0., 40.), egui::Modifiers::SHIFT);
    assert_eq!(heights(&mut d), (original.0 + 12., original.1));
    wheel(&mut d, "timeline.track.A1.target", egui::vec2(-40., 0.), egui::Modifiers::SHIFT);
    assert_eq!(heights(&mut d), (original.0 + 12., original.1 - 12.));
    assert_eq!(d.view(), view);
    wheel(&mut d, "timeline.tracks", egui::vec2(0., -40.), egui::Modifiers::SHIFT);
    assert!(d.view().0 > view.0);
    assert_eq!(heights(&mut d), (original.0 + 12., original.1 - 12.));
}

#[test]
fn native_horizontal_wheel_scrolls_time_under_both_preferences() {
    let mut d = Driver::demo();
    for mode in ["vertical", "horizontal"] {
        d.app().session.prefs.timeline.mouse_scrolling = mode.into();
        d.set_view(2., 160.);
        wheel(&mut d, "timeline.tracks", egui::vec2(-40., 0.), egui::Modifiers::NONE);
        assert!(d.view().0 > 2., "{mode}");
        assert_eq!(d.view().1, 160.);
    }
}

#[test]
fn shift_wheel_is_scoped_to_the_native_timeline_window() {
    let mut d = Driver::demo();
    let events = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let input_events = events.clone();
    let opened = std::sync::Arc::new(std::sync::Mutex::new(None));
    let record = opened.clone();
    egui::Context::set_immediate_viewport_renderer(move |ctx, mut viewport| {
        let size = viewport.builder.inner_size.unwrap_or(egui::vec2(900., 600.));
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
        let info = egui::ViewportInfo { inner_rect: Some(screen), focused: Some(true), ..Default::default() };
        let id = viewport.ids.this;
        *record.lock().unwrap() = Some((id, info.clone()));
        let input = egui::RawInput {
            viewport_id: id,
            viewports: std::iter::once((id, info)).collect(),
            screen_rect: Some(screen),
            events: std::mem::take(&mut *input_events.lock().unwrap()),
            ..Default::default()
        };
        ctx.run_ui(input, |ui| (viewport.viewport_ui_cb)(ui)).textures_delta.clear();
    });
    d.harness.ctx.set_embed_viewports(false);
    d.harness.input_mut().viewports.entry(egui::ViewportId::ROOT).or_default().outer_rect =
        Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1600., 1000.)));
    d.ok("ui.menu.invoke", json!({"id":"window.floatPanel","params":{"panel":"Timeline","rect":[0,0,900,600]}}));
    d.frames(4);
    let (id, info) = opened.lock().unwrap().clone().expect("native window opened");
    d.harness.input_mut().viewports.insert(id, info);
    d.set_view(2., 160.);
    let row = d.app().tl.rows.iter().find(|r| r.kind == craft::timeline::TrackKind::Video && r.visible.is_positive()).unwrap();
    let pos = egui::pos2(row.lane_left - 10., row.visible.center().y);
    let before = d.app().ui.timeline.video_track_h;
    let view = d.view();
    let turn = [
        egui::Event::PointerMoved(pos),
        egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0., 40.),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Unknown,
            modifiers: egui::Modifiers::SHIFT,
        },
    ];
    d.harness.input_mut().events.extend(turn.clone());
    d.frames(2);
    assert_eq!(d.app().ui.timeline.video_track_h, before);
    events.lock().unwrap().extend(turn);
    d.frames(3);
    assert_eq!(d.app().ui.timeline.video_track_h, before + 12.);
    assert_eq!(d.view(), view);
}

/// A press as a US keyboard sends it: the key it types, the key's position, the modifiers and the text.
fn press_typed(d: &mut Driver, key: egui::Key, physical: egui::Key, modifiers: egui::Modifiers, text: &str) {
    let events = &mut d.harness.input_mut().events;
    events.push(egui::Event::ModifiersChanged(modifiers));
    events.push(egui::Event::Key { key, physical_key: Some(physical), pressed: true, repeat: false, modifiers });
    events.push(egui::Event::Text(text.into()));
    events.push(egui::Event::Key { key, physical_key: Some(physical), pressed: false, repeat: false, modifiers });
    events.push(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
    d.frames(3);
}

/// Shift+= and Shift+- are Expand and Minimize All Tracks with the Timeline focused, as the app lists them: they change
/// the tracks' heights and leave the zoom alone, while plain = still zooms in. Shift+= (which types +) used to zoom in:
/// the time area's Zoom In took + and, through the key's plain = fallback, = too, before the app's Shift+= was tried.
#[test]
fn shift_equals_and_shift_minus_expand_and_minimize_all_tracks() {
    let shift = egui::Modifiers::SHIFT;
    let mut d = Driver::demo();
    let first = d.app().session.active_sequence().expect("sequence").video_tracks[0].items[0].id.0;
    d.ok("ui.click", json!({"id": format!("timeline.clip.{first}")}));
    d.frames(3);
    let heights = |d: &mut Driver| (d.app().ui.timeline.video_track_h, d.app().ui.timeline.audio_track_h);
    let zoom = |d: &mut Driver| format!("{:?}", d.app().ui.timeline.time);
    let (h0, z0) = (heights(&mut d), zoom(&mut d));
    press_typed(&mut d, egui::Key::Plus, egui::Key::Equals, shift, "+");
    let expanded = heights(&mut d);
    assert!(expanded.0 > h0.0 && expanded.1 > h0.1, "Shift+= expands every track: {h0:?} to {expanded:?}");
    assert_eq!(zoom(&mut d), z0, "Shift+= leaves the zoom alone");
    press_typed(&mut d, egui::Key::Minus, egui::Key::Minus, shift, "_");
    let minimized = heights(&mut d);
    assert!(minimized.0 < h0.0 && minimized.1 < h0.1, "Shift+- minimizes every track: {h0:?} to {minimized:?}");
    assert_eq!(zoom(&mut d), z0, "Shift+- leaves the zoom alone");
    press_typed(&mut d, egui::Key::Equals, egui::Key::Equals, egui::Modifiers::NONE, "=");
    assert_ne!(zoom(&mut d), z0, "plain = still zooms in");
}
