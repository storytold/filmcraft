//! Headless UI tests of the Timeline zoom bar: thumb scrolling, edge zooming, custom Controls bindings, and cursor feedback.

use crate::support::{Drive, builder, demo_session, driver, f32x4, launch, screenshot, start};
use egui::CursorIcon;
use filmcraft_ui_egui::panels::timeline::max_scroll;
use serde_json::json;

driver! {
    Driver {
        /// Where the pointer was last put by `move_to` or `press`.
        pointer: egui::Pos2,
    }
}

impl Driver {
    fn demo() -> Self {
        let (harness, tx) = launch(demo_session(), builder());
        start(Driver { harness, tx, pointer: egui::Pos2::ZERO })
    }
}

impl Driver {
    fn rect(&mut self, id: &str) -> [f32; 4] {
        f32x4(self.expect_rect(id))
    }

    /// (time at the left edge, zoom, video scroll, audio scroll), once the view has settled.
    fn view(&mut self) -> (f64, f64, f32, f32) {
        for _ in 0..200 {
            let v = &self.app().ui.timeline;
            if v.pps == v.target_pps && v.scroll == v.target_scroll {
                break;
            }
            self.frames(1);
        }
        let v = &self.app().ui.timeline;
        assert!(
            (v.pps - v.target_pps).abs() <= 1e-6 * v.target_pps.abs().max(1.0) && (v.scroll - v.target_scroll).abs() <= 1e-6,
            "the live Timeline view never reached its target: pps {} of {}, scroll {} of {}",
            v.pps,
            v.target_pps,
            v.scroll,
            v.target_scroll
        );
        (v.scroll, v.pps, v.v_scroll, v.a_scroll)
    }

    /// The demo sequence with enough tracks to scroll both halves, at a known zoom.
    fn tall() -> Driver {
        let mut d = Driver::demo();
        d.exec("sequence.addTracks", json!({"video": 12, "audio": 12}));
        d.ok("ui.set", json!({"timeline": {"pps": 50.0, "scroll": 4.0}}));
        d.frames(4);
        assert_eq!(d.view(), (4.0, 50.0, 0.0, 0.0));
        d
    }

    fn seconds(&mut self) -> f64 {
        self.app().session.active_sequence().unwrap().duration().seconds()
    }

    /// Move the pointer to `(x, y)` a few points per frame, as a mouse does (a button held stays
    /// held), and let the Timeline react.
    fn move_to(&mut self, x: f32, y: f32) {
        let (from, to) = (self.pointer, egui::pos2(x, y));
        let steps = ((to - from).length() / 20.0).ceil().max(1.0) as usize;
        for i in 1..=steps {
            self.harness.input_mut().events.push(egui::Event::PointerMoved(from + (to - from) * (i as f32 / steps as f32)));
            self.frames(1);
        }
        self.pointer = to;
        self.frames(2);
    }

    /// Press the primary button at `(x, y)`.
    fn press(&mut self, x: f32, y: f32) {
        let pos = egui::pos2(x, y);
        let events = &mut self.harness.input_mut().events;
        events.push(egui::Event::PointerMoved(pos));
        events.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
        self.pointer = pos;
        self.frames(1);
    }

    fn release(&mut self, x: f32, y: f32) {
        let pos = egui::pos2(x, y);
        self.harness.input_mut().events.push(egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: Default::default(),
        });
        self.frames(2);
    }

    /// The cursor the last frame asked for.
    fn cursor(&self) -> CursorIcon {
        self.harness.output().platform_output.cursor_icon
    }

    fn shift(&mut self, down: bool) {
        self.harness.input_mut().events.push(egui::Event::ModifiersChanged(if down { egui::Modifiers::SHIFT } else { egui::Modifiers::default() }));
    }
}

#[test]
fn shift_drag_hides_the_zoom_bar_cursor_while_the_view_still_moves() {
    let mut d = Driver::tall();
    d.app().session.state.timeline_ui.control_alternate_drag_speed = "Shift + Drag".into();
    d.ok("ui.set", json!({"timeline": {"scroll": 0.0}}));
    d.frames(3);
    let thumb = d.rect("timeline.zoomBar");
    let start = egui::pos2(thumb[0] + thumb[2] * 0.6, thumb[1] + thumb[3] * 0.5);
    d.press(start.x, start.y);
    d.shift(true);
    d.frames(1);
    assert!(d.harness.ctx.input(|input| input.modifiers.shift), "the headless drag holds Shift");
    let pin = start + egui::vec2(8.0, 0.0);
    d.harness.input_mut().events.push(egui::Event::PointerMoved(pin));
    d.frames(1);

    assert!(d.app().tl.zoombar_cursor_lock.is_some(), "the active drag takes the cursor capture pin");
    let moved = pin + egui::vec2(24.0, 0.0);
    d.harness.input_mut().events.push(egui::Event::PointerMoved(moved));
    d.frames(1);
    assert_eq!(d.harness.output().platform_output.cursor_icon, CursorIcon::None, "the runtime hides the cursor for the active Shift drag");
    assert!(d.view().0 > 0.0, "the zoom slider continues to move the timeline while the pointer is hidden");

    d.shift(false);
    d.release(moved.x, moved.y);
    assert!(d.app().tl.zoombar_cursor_lock.is_none(), "releasing the drag relinquishes cursor capture");
}

#[test]
fn shift_drag_speed_presets_change_visible_timeline_motion() {
    let mut results = Vec::new();
    for (name, index, custom) in [("0.5x", 1, false), ("1x", 2, false), ("10x", 4, true)] {
        let (harness, tx) = launch(demo_session(), builder().with_pixels_per_point(1.5));
        let mut d = start(Driver { harness, tx, pointer: egui::Pos2::ZERO });
        d.ok("ui.set", json!({"timeline": {"pps": 50.0, "scroll": 0.0}}));
        d.frames(4);
        d.ok("ui.click", json!({"id": "timeline.zoomBar", "button": "right"}));
        let speed_slider = d.rect("timeline.zoomBar.settings.shiftDragSpeed.slider");
        let margin = (speed_slider[2] * 0.09).max(18.0);
        let left = speed_slider[0] + margin;
        let right = speed_slider[0] + speed_slider[2] - margin;
        let choice_x = left + (right - left) * index as f32 / 4.0;
        d.ok("ui.click", json!({"x": choice_x, "y": speed_slider[1] + 16.0}));
        if custom {
            d.ok("ui.click", json!({"id": "timeline.zoomBar.settings.shiftDragSpeed"}));
            d.ok("ui.type", json!({"text": "10"}));
            d.ok("ui.key", json!({"key": "Enter"}));
        }
        d.ok("ui.click", json!({"x": 300.0, "y": 500.0}));
        d.ok("ui.set", json!({"timeline": {"scroll": 0.0}}));
        d.frames(4);
        let thumb = d.rect("timeline.zoomBar");
        let from = egui::pos2(thumb[0] + thumb[2] * 0.6, thumb[1] + thumb[3] * 0.5);
        let to = from + egui::vec2(20.0, 0.0);
        d.ok("ui.drag", json!({"from": {"x": from.x, "y": from.y}, "to": {"x": to.x, "y": to.y}, "steps": 12, "modifiers": {"shift": true}}));
        let moved_to = d.view().0;
        results.push(json!({"speed": name, "startScroll": 0.0, "scroll": moved_to, "zoomBarRect": thumb}));
    }

    let slow = results[0]["scroll"].as_f64().unwrap_or_default();
    let normal = results[1]["scroll"].as_f64().unwrap_or_default();
    let fast = results[2]["scroll"].as_f64().unwrap_or_default();
    assert!(slow > 0.0 && slow < normal && normal < fast, "Shift drag motion scales with the UI speed choices: {results:?}");
    if let Some(directory) = std::env::var_os("FILMCRAFT_UI_SNAPSHOT_DIR") {
        let path = std::path::PathBuf::from(directory).join("shift-drag-speed-results.json");
        let artifact = json!({"build": "current source", "project": "Demo", "window": [1600.0, 980.0], "pixelsPerPoint": 1.5, "pps": 50.0, "dragPoints": 20.0, "modifier": "Shift", "results": results});
        std::fs::write(path, serde_json::to_vec_pretty(&artifact).expect("serialize Shift-drag comparison")).expect("write Shift-drag comparison artifact");
    }
}

#[test]
fn disabled_playhead_centering_keeps_both_edge_zooms_anchored_at_the_view_center() {
    let mut d = Driver::tall();
    d.app().session.state.timeline_ui.playhead_centering = false;
    d.ok("ui.set", json!({"timeline": {"pps": 50.0, "scroll": 60.0}}));
    d.exec("playhead.set", json!({"timecode": "00:01:05:00"}));
    d.frames(4);
    assert!(!d.app().session.state.timeline_ui.playhead_centering, "the test has playhead centering disabled");

    // the visible lanes: the framework Timeline lays its lanes 17 points wider, under its own (hidden) vertical bar
    let view_width = f64::from(d.app().last_timeline_width);
    let (scroll_before, pps_before, ..) = d.view();
    let center_before = scroll_before + view_width / (2.0 * pps_before);
    let thumb = d.rect("timeline.zoomBar");
    let y = thumb[1] + thumb[3] / 2.0;
    d.ok("ui.drag", json!({"from": {"x": thumb[0] + thumb[2] - 3.0, "y": y}, "to": {"x": thumb[0] + thumb[2] + 60.0, "y": y}, "steps": 8}));
    let (scroll_after_right, pps_after_right, ..) = d.view();
    assert!(!d.app().session.state.timeline_ui.playhead_centering, "playhead centering remains disabled during the edge drag");
    assert!(pps_after_right < pps_before, "the right edge zooms out");
    let center_after_right = scroll_after_right + view_width / (2.0 * pps_after_right);
    assert!((center_after_right - center_before).abs() < 1e-6, "right-edge zoom keeps the viewport center fixed: {center_before} -> {center_after_right}");

    let thumb = d.rect("timeline.zoomBar");
    let y = thumb[1] + thumb[3] / 2.0;
    d.ok("ui.drag", json!({"from": {"x": thumb[0] + 3.0, "y": y}, "to": {"x": thumb[0] + 60.0, "y": y}, "steps": 8}));
    let (scroll_after_left, pps_after_left, ..) = d.view();
    assert!(pps_after_left > pps_after_right, "the left edge zooms back in");
    let center_after_left = scroll_after_left + view_width / (2.0 * pps_after_left);
    assert!((center_after_left - center_before).abs() < 1e-6, "left-edge zoom keeps the viewport center fixed: {center_before} -> {center_after_left}");
}

#[test]
fn minimap_color_picker_is_visible_and_interactive_above_its_flyout() {
    let mut d = Driver::demo();
    d.app().session.state.timeline_ui.alternate_slider_position = true;
    d.frames(2);
    d.ok("ui.click", json!({"id": "timeline.zoomBar", "button": "right"}));
    let minimap_row = d.rect("timeline.zoomBar.settings.sliderMinimap");
    d.move_to(minimap_row[0] + minimap_row[2] / 2.0, minimap_row[1] + minimap_row[3] / 2.0);
    let swatch = d.rect("timeline.zoomBar.settings.positionIndicatorColor.swatch");
    d.ok("ui.click", json!({"x": swatch[0] + swatch[2] / 2.0, "y": swatch[1] + swatch[3] / 2.0}));
    d.frames(2);

    let wheel = d.rect("timeline.zoomBar.settings.positionIndicatorColor.wheel");
    let screen = d.harness.ctx.content_rect();
    assert!(wheel[0] >= screen.left() && wheel[1] >= screen.top(), "picker starts inside the window: {wheel:?}, {screen:?}");
    assert!(wheel[0] + wheel[2] <= screen.right() && wheel[1] + wheel[3] <= screen.bottom(), "picker stays inside the window: {wheel:?}, {screen:?}");
    let before = d.app().session.state.timeline_ui.position_indicator_color.clone();
    d.ok("ui.click", json!({"x": wheel[0] + wheel[2] / 2.0, "y": wheel[1] + wheel[3] / 2.0}));
    d.frames(2);
    assert_ne!(d.app().session.state.timeline_ui.position_indicator_color, before, "the wheel receives clicks above the flyout");
}

#[test]
fn the_scroll_bar_thumb_follows_the_pointer_and_reaches_both_ends() {
    let mut d = Driver::tall();
    let seconds = d.seconds();
    let track = d.rect("timeline.zoomBar.track");
    let limit = max_scroll(seconds, d.rect("timeline.tracks")[2], 50.0);
    // at the start the thumb is at the left end of the bar, and wide enough to grab
    d.ok("ui.set", json!({"timeline": {"scroll": 0.0}}));
    d.frames(3);
    let thumb = d.rect("timeline.zoomBar");
    assert!((thumb[0] - track[0]).abs() < 0.5 && thumb[2] >= 30.0 && thumb[2] < track[2], "{thumb:?} in {track:?}");
    // dragged by its middle it moves with the pointer, and the view with it
    let y = thumb[1] + thumb[3] / 2.0;
    let grab = thumb[0] + thumb[2] / 2.0;
    d.ok("ui.drag", json!({"from": {"x": grab, "y": y}, "to": {"x": grab + 300.0, "y": y}, "steps": 10}));
    d.frames(3);
    let moved = d.rect("timeline.zoomBar");
    assert!((moved[0] - thumb[0] - 300.0).abs() < 2.0, "the thumb went {} points for a 300 point drag", moved[0] - thumb[0]);
    let travel = (track[2] - thumb[2]) as f64;
    assert!((d.view().0 - 300.0 / travel * limit).abs() < limit * 0.01, "{}", d.view().0);
    assert_eq!(d.view().1, 50.0, "a drag by the middle does not zoom");
    // dragged past the right end it stops there: the view is at its limit
    let grab = moved[0] + moved[2] / 2.0;
    d.ok("ui.drag", json!({"from": {"x": grab, "y": y}, "to": {"x": track[0] + track[2] + 400.0, "y": y}, "steps": 10}));
    d.frames(3);
    let right = d.rect("timeline.zoomBar");
    assert!((right[0] + right[2] - (track[0] + track[2])).abs() < 0.5, "{right:?}");
    assert!((d.view().0 - limit).abs() < 1e-6);
    // and from the right end it comes back: dragged left it leaves the end and follows again
    let grab = right[0] + right[2] / 2.0;
    d.ok("ui.drag", json!({"from": {"x": grab, "y": y}, "to": {"x": grab - 250.0, "y": y}, "steps": 10}));
    d.frames(3);
    let back = d.rect("timeline.zoomBar");
    assert!((right[0] - back[0] - 250.0).abs() < 2.0, "{back:?} from {right:?}");
    // all the way left: the start of the sequence
    let grab = back[0] + back[2] / 2.0;
    d.ok("ui.drag", json!({"from": {"x": grab, "y": y}, "to": {"x": track[0] - 500.0, "y": y}, "steps": 10}));
    d.frames(3);
    assert_eq!(d.view().0, 0.0);
    assert!((d.rect("timeline.zoomBar")[0] - track[0]).abs() < 0.5);
    // a click on the bar beside the thumb brings the thumb there
    let target = track[0] + track[2] * 0.6;
    d.ok("ui.click", json!({"x": target, "y": y}));
    d.frames(3);
    let jumped = d.rect("timeline.zoomBar");
    assert!((jumped[0] + jumped[2] / 2.0 - target).abs() < 2.0, "{jumped:?}");
    // the handles at its ends still zoom: the right one out, the left edge of the view staying
    let at = d.view().0;
    d.ok("ui.drag", json!({"from": {"x": jumped[0] + jumped[2] - 3.0, "y": y}, "to": {"x": jumped[0] + jumped[2] + 60.0, "y": y}, "steps": 8}));
    d.frames(3);
    let (scroll, pps, ..) = d.view();
    assert!(pps < 50.0 && (scroll - at).abs() < 1e-6, "{pps} {scroll}");
}

#[test]
fn zoom_bar_remains_interactive_when_the_minimap_is_disabled() {
    let mut d = Driver::tall();
    d.app().session.state.timeline_ui.slider_minimap = false;
    d.frames(2);

    let (thumb, _track, y) = zoom_bar_at_start(&mut d);
    let start = d.view().0;
    d.ok(
        "ui.drag",
        json!({
            "from": {"x": thumb[0] + thumb[2] / 2.0, "y": y},
            "to": {"x": thumb[0] + thumb[2] / 2.0 + 80.0, "y": y},
            "steps": 8
        }),
    );
    d.frames(2);

    assert!(d.view().0 > start, "the zoom bar still pans the Timeline without minimap layers");
}

/// The zoom bar with the view at the start: the thumb at the left end of the track. Returns the
/// thumb (x, y, width, height), the track, and the y of the bar's middle.
fn zoom_bar_at_start(d: &mut Driver) -> ([f32; 4], [f32; 4], f32) {
    d.ok("ui.set", json!({"timeline": {"scroll": 0.0}}));
    d.frames(3);
    let (thumb, track) = (d.rect("timeline.zoomBar"), d.rect("timeline.zoomBar.track"));
    (thumb, track, thumb[1] + thumb[3] / 2.0)
}

/// The zoom bar's circular end handles are clickable controls; hover shows a hand. The middle of
/// the thumb scrolls and the bar beside it jumps, which keep the normal pointer.
#[test]
fn zoom_bar_end_handles_show_a_pointer_cursor_on_hover() {
    let mut d = Driver::tall();
    let (thumb, track, y) = zoom_bar_at_start(&mut d);
    d.move_to(thumb[0] + 3.0, y);
    assert_eq!(d.cursor(), CursorIcon::PointingHand, "left handle");
    d.move_to(thumb[0] + thumb[2] - 3.0, y);
    assert_eq!(d.cursor(), CursorIcon::PointingHand, "right handle");
    d.move_to(thumb[0] + thumb[2] / 2.0, y);
    assert_eq!(d.cursor(), CursorIcon::Default, "middle of the thumb");
    let beside = track[0] + track[2] - 20.0;
    assert!(beside > thumb[0] + thumb[2] + 9.0, "the probe is on the bar beside the thumb: {thumb:?} {track:?}");
    d.move_to(beside, y);
    assert_eq!(d.cursor(), CursorIcon::Default, "the bar beside the thumb");
}

#[test]
fn visible_zoom_bar_controls_capture_a_shortcut_and_close() {
    let mut d = Driver::demo();
    d.ok("ui.click", json!({"id": "timeline.zoomBar", "button": "right"}));
    d.frames(3);

    let controls = d.rect("timeline.zoomBar.settings.controls");
    d.ok("ui.move", json!({"x": controls[0] + controls[2] / 2.0, "y": controls[1] + controls[3] / 2.0}));
    d.frames(2);
    d.rect("timeline.zoomBar.settings.controlsFlyout.box0");
    d.ok("ui.click", json!({"id": "timeline.zoomBar.settings.controlsFlyout.box0"}));
    d.frames(2);
    d.ok("ui.key", json!({"key": "F9"}));
    d.frames(2);
    assert_eq!(d.app().session.state.timeline_ui.control_center_on_playhead, "F9", "the visible Controls flyout captures the key");

    d.ok("ui.click", json!({"x": 1550.0, "y": 40.0}));
    d.frames(2);
    let settings = d.ok("ui.elements", json!({"prefix": "timeline.zoomBar.settings.controls"}));
    assert!(settings.as_array().is_some_and(Vec::is_empty), "clicking outside closes the visible zoom-bar popup");
}

#[test]
fn each_conflicting_controls_binding_shows_its_own_warning() {
    let mut d = Driver::demo();
    d.app().session.shortcuts.set_gesture("timeline.sliderExplode", "Double Click").expect("assign the conflicting gesture");
    d.app().session.state.timeline_ui.control_explode_slider = "Double Click".into();

    d.ok("ui.click", json!({"id": "timeline.zoomBar", "button": "right"}));
    d.frames(3);
    let controls = d.rect("timeline.zoomBar.settings.controls");
    d.ok("ui.move", json!({"x": controls[0] + controls[2] / 2.0, "y": controls[1] + controls[3] / 2.0}));
    d.frames(3);

    d.rect("timeline.zoomBar.settings.controlsFlyout.conflict0");
    d.rect("timeline.zoomBar.settings.controlsFlyout.conflict1");
}

#[test]
fn recording_zoom_timeline_triple_click_shows_both_conflict_warnings() {
    let (harness, tx) = launch(demo_session(), builder().wgpu());
    let mut d = start(Driver { harness, tx, pointer: egui::Pos2::ZERO });
    d.ok("ui.click", json!({"id": "timeline.zoomBar", "button": "right"}));
    d.frames(3);

    let controls = d.rect("timeline.zoomBar.settings.controls");
    d.ok("ui.move", json!({"x": controls[0] + controls[2] / 2.0, "y": controls[1] + controls[3] / 2.0}));
    d.frames(3);
    let zoom_binding = d.rect("timeline.zoomBar.settings.controlsFlyout.box4");
    d.ok("ui.click", json!({"x": zoom_binding[0] + zoom_binding[2] / 2.0, "y": zoom_binding[1] + zoom_binding[3] / 2.0}));
    d.frames(2);
    assert_eq!(
        d.harness.ctx.data(|data| data.get_temp::<Option<usize>>(egui::Id::unique("tl-controls-listening")).flatten()),
        Some(7),
        "clicking Zoom Timeline's binding row starts UI capture"
    );
    // A triple click is three pointer gestures delivered through the same UI control path as a
    // user clicking Zoom Timeline's binding row; no capture state or shortcut is assigned here.
    // Record three distinct native pointer clicks on the noninteractive label beside the binding
    // box: this keeps Controls open and cannot restart capture on the binding button.
    let y = zoom_binding[1] + zoom_binding[3] / 2.0;
    let start_time = d.harness.ctx.input(|input| input.time);
    for (index, offset) in [0.0, 2.0, 4.0].into_iter().enumerate() {
        let pos = egui::pos2(zoom_binding[0] - 40.0 - offset, y);
        let events = &mut d.harness.input_mut().events;
        events.push(egui::Event::PointerMoved(pos));
        events.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
        events.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
        d.harness.input_mut().time = Some(start_time + index as f64 * 0.1);
        d.frames(1);
    }

    let captured = d.app().session.state.timeline_ui.timeline_control_bindings.get(3).cloned();
    assert_eq!(
        captured.as_deref(),
        Some("Triple Click"),
        "UI capture stored {captured:?}; listen state {:?}; pending {:?}; status {:?}",
        d.harness.ctx.data(|data| data.get_temp::<Option<usize>>(egui::Id::unique("tl-controls-listening")).flatten()),
        d.harness.ctx.data(|data| data.get_temp::<(String, u8, f64)>(egui::Id::unique("tl-controls-pending-click"))),
        d.app().ui.status
    );

    assert_eq!(d.app().session.shortcuts.primary("timeline.zoomScroll").as_deref(), Some("Triple Click"));
    let first = d.rect("timeline.zoomBar.settings.controlsFlyout.conflict1");
    let second = d.rect("timeline.zoomBar.settings.controlsFlyout.conflict4");
    let path = screenshot(&mut d, "zoom-timeline-triple-click-conflicts");
    let image = image::open(&path).expect("rendered Controls flyout screenshot").to_rgba8();
    let has_warning_pixels = |rect: [f32; 4]| {
        let ppp = image.width() as f32 / 1600.0;
        let (x0, y0, x1, y1) = (
            (rect[0] * ppp).floor().max(0.0) as u32,
            (rect[1] * ppp).floor().max(0.0) as u32,
            ((rect[0] + rect[2]) * ppp).ceil().min(image.width() as f32) as u32,
            ((rect[1] + rect[3]) * ppp).ceil().min(image.height() as f32) as u32,
        );
        (y0..y1).any(|y| {
            (x0..x1).any(|x| {
                let pixel = image.get_pixel(x, y).0;
                pixel[0] > 200 && (100..230).contains(&pixel[1]) && pixel[2] < 150
            })
        })
    };
    assert!(has_warning_pixels(first), "the Explode Slider conflict has a visible warning in {path:?}");
    assert!(has_warning_pixels(second), "Zoom Timeline's own conflict has a visible warning in {path:?}");
}

/// A handle drag goes on whatever the pointer is over: it zooms from anywhere, so the arrow stays
/// while the pointer is off the bar, over the tracks, and goes when the button is released.
#[test]
fn zoom_bar_handle_drag_keeps_the_resize_cursor_off_the_bar() {
    let mut d = Driver::tall();
    let (thumb, _, y) = zoom_bar_at_start(&mut d);
    let handle = thumb[0] + thumb[2] - 3.0;
    let before = d.app().ui.timeline.target_pps;
    d.press(handle, y);
    d.move_to(handle + 40.0, y);
    let after = d.app().ui.timeline.target_pps;
    assert!(after < before, "the right handle dragged right zooms out: {before} -> {after}");
    assert_eq!(d.cursor(), CursorIcon::ResizeHorizontal, "dragging along the bar");
    d.move_to(handle + 40.0, y - 300.0);
    assert_eq!(d.cursor(), CursorIcon::ResizeHorizontal, "dragging over the tracks");
    d.release(handle + 40.0, y - 300.0);
    assert_ne!(d.cursor(), CursorIcon::ResizeHorizontal, "button released, pointer over the tracks");
}

/// Dragging the thumb by its middle scrolls: with the thumb stopped at the end of the bar the
/// pointer can sit where a handle is, and must not show the zoom arrow.
#[test]
fn zoom_bar_middle_drag_never_shows_the_resize_cursor() {
    let mut d = Driver::tall();
    let (thumb, track, y) = zoom_bar_at_start(&mut d);
    d.press(thumb[0] + thumb[2] / 2.0, y);
    d.move_to(thumb[0] + thumb[2] / 2.0 + 60.0, y);
    d.move_to(track[0] + track[2] - 3.0, y);
    let end = d.rect("timeline.zoomBar");
    assert!((end[0] + end[2] - (track[0] + track[2])).abs() < 0.5, "the thumb is at the end of the bar: {end:?}");
    assert_eq!(d.cursor(), CursorIcon::Default, "pointer over the right handle's place");
    d.release(track[0] + track[2] - 3.0, y);
}

#[test]
fn pending_zoom_setting_change_flushes_after_its_popup_stops_drawing() {
    let mut d = Driver::demo();
    let before = d.app().session.view_epoch;
    let key = egui::Id::unique("tl-zoombar-view-pending");
    d.harness.ctx.data_mut(|data| data.insert_temp(key, true));
    let pos = egui::pos2(30.0, 30.0);
    d.harness.input_mut().events.extend([
        egui::Event::PointerMoved(pos),
        egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE },
    ]);
    d.frames(1);
    assert_eq!(d.app().session.view_epoch, before, "the setting is not committed before its drag ends");
    assert_eq!(d.harness.ctx.data(|data| data.get_temp::<bool>(key)), Some(true));

    d.harness.input_mut().events.push(egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: egui::Modifiers::NONE,
    });
    d.frames(1);
    assert_eq!(d.app().session.view_epoch, before + 1, "the app UI pass commits the pending view change even when the settings popup is not drawn");
    assert_eq!(d.harness.ctx.data(|data| data.get_temp::<bool>(key)), None);
}

/// Moved here from the lib tests, which cannot run the whole Timeline frame: while either end handle is held and the
/// pointer is still close to it, the cursor stays the pointing hand, not the resize arrow.
#[test]
fn full_timeline_keeps_pointer_cursor_during_either_zoom_edge_drag() {
    for side in ["left", "right"] {
        let mut d = Driver::tall();
        let (thumb, track, y) = zoom_bar_at_start(&mut d);
        let sign = if side == "left" { 1.0 } else { -1.0 };
        let edge = if side == "left" { thumb[0] + track[3] / 2.0 } else { thumb[0] + thumb[2] - 1.0 };
        d.press(edge, y);
        for step in [2.0, 4.0] {
            d.move_to(edge + sign * step, y);
            assert_eq!(d.cursor(), CursorIcon::PointingHand, "the complete Timeline frame keeps a pointer cursor during the {side} zoom-edge drag");
        }
        d.release(edge + sign * 4.0, y);
    }
}
