//! Headless UI tests of scrolling the Timeline: what the wheel does with each modifier, how far
//! the view can go, and the zoom scroll bar. Premiere Pro 26.5.2 on macOS, checked in the app: the
//! wheel moves the tracks up and down, Cmd + wheel moves the Timeline sideways, Option + wheel
//! zooms, and the view stops ten minutes past the end of the sequence.

use crate::support::{Drive, builder, demo_session, driver, f32x4, launch, start};
use egui::CursorIcon;
use filmcraft_ui_egui::panels::timeline::{max_scroll, timeline_extent};
use serde_json::{Value, json};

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

    fn menu_command(&mut self, command: &str, params: Value) -> Value {
        self.ok("ui.menu.invoke", json!({"id": command, "params": params}))
    }
}

impl Driver {
    fn rect(&mut self, id: &str) -> [f32; 4] {
        f32x4(self.expect_rect(id))
    }

    /// Turn the wheel over the tracks (`fy`: 0.2 is among the video tracks, 0.8 among the audio
    /// tracks), with modifiers.
    fn wheel(&mut self, fy: f64, dx: f64, dy: f64, modifiers: Value) {
        self.ok("ui.scroll", json!({"id": "timeline.tracks", "fx": 0.5, "fy": fy, "dx": dx, "dy": dy, "modifiers": modifiers}));
        self.frames(3);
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
        (v.target_scroll, v.target_pps, v.v_scroll, v.a_scroll)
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
}

fn none() -> Value {
    json!({})
}

#[test]
fn the_wheel_moves_the_tracks_up_and_down() {
    let mut d = Driver::tall();
    d.app().session.prefs.timeline.mouse_scrolling = "vertical".into();
    assert_eq!(d.app().session.prefs.timeline.mouse_scrolling, "vertical");
    // over the video tracks: wheeling up brings the higher tracks in (Video 1 is at the bottom)
    d.wheel(0.2, 0.0, 40.0, none());
    assert_eq!(d.view(), (4.0, 50.0, 40.0, 0.0), "the video tracks moved, nothing else");
    d.wheel(0.2, 0.0, -25.0, none());
    assert_eq!(d.view(), (4.0, 50.0, 15.0, 0.0));
    // over the audio tracks: wheeling down brings the lower tracks in
    d.wheel(0.8, 0.0, -30.0, none());
    assert_eq!(d.view(), (4.0, 50.0, 15.0, 30.0));
    // neither half goes past its first or last track
    d.wheel(0.2, 0.0, -1e6, none());
    d.wheel(0.8, 0.0, 1e6, none());
    assert_eq!(d.view(), (4.0, 50.0, 0.0, 0.0));
    d.wheel(0.8, 0.0, -1e6, none());
    let (_, _, _, lowest) = d.view();
    assert!(lowest > 100.0 && lowest < 15.0 * 200.0, "{lowest}");
}

#[test]
fn cmd_wheel_moves_the_timeline_sideways_and_option_wheel_zooms() {
    let mut d = Driver::tall();
    d.app().session.prefs.timeline.mouse_scrolling = "vertical".into();
    // Cmd + wheel: sideways, a point of wheel for a point of Timeline; the tracks stay
    d.wheel(0.2, 0.0, -100.0, json!({"command": true}));
    assert_eq!(d.view(), (6.0, 50.0, 0.0, 0.0), "100 points at 50 points a second: 2 s later");
    d.wheel(0.8, 0.0, 250.0, json!({"command": true}));
    assert_eq!(d.view(), (1.0, 50.0, 0.0, 0.0));
    d.wheel(0.8, 0.0, 1e5, json!({"command": true}));
    assert_eq!(d.view().0, 0.0, "not before the start");
    // Option + wheel: zoom about the pointer; it is not what Cmd + wheel does
    d.ok("ui.set", json!({"timeline": {"scroll": 4.0}}));
    d.frames(3);
    let tracks = d.rect("timeline.tracks");
    let under_pointer = 4.0 + (tracks[2] as f64 * 0.5) / 50.0;
    d.wheel(0.2, 0.0, 20.0, json!({"alt": true}));
    let (scroll, pps, v, a) = d.view();
    assert!((pps - 60.0).abs() < 1e-6, "zoomed in by a fifth: {pps}");
    assert!((scroll + (tracks[2] as f64 * 0.5) / pps - under_pointer).abs() < 0.02, "the time under the pointer stays there: {scroll}");
    assert_eq!((v, a), (0.0, 0.0));
    d.wheel(0.2, 0.0, -20.0, json!({"alt": true}));
    assert!((d.view().1 - 48.0).abs() < 1e-6, "and out again");
    // a sideways gesture (trackpad swipe, tilt wheel) is sideways whatever is held; so is Shift
    d.ok("ui.set", json!({"timeline": {"pps": 50.0, "scroll": 4.0}}));
    d.frames(3);
    d.wheel(0.2, -50.0, 5.0, none());
    assert_eq!(d.view(), (5.0, 50.0, 0.0, 0.0));
    d.wheel(0.2, 0.0, -50.0, json!({"shift": true}));
    assert_eq!(d.view(), (6.0, 50.0, 0.0, 0.0));
}

#[test]
fn regular_wheel_over_either_track_section_scrolls_both_sides_horizontally_together() {
    let mut d = Driver::tall();
    for (side, fy) in [("video", 0.2), ("audio", 0.8)] {
        let (before, zoom_before, video_before, audio_before) = d.view();
        d.wheel(fy, 0.0, -100.0, none());
        let (after, zoom_after, video_after, audio_after) = d.view();

        assert!(after > before, "regular scrolling over {side} moves the shared Timeline to the right: {before} -> {after}");
        assert_eq!(zoom_after, zoom_before, "regular scrolling over {side} does not zoom");
        assert_eq!(video_after, video_before, "regular scrolling over {side} does not move the video rows vertically");
        assert_eq!(audio_after, audio_before, "regular scrolling over {side} does not move the audio rows vertically");
    }
}

/// Settings ▸ Timeline ▸ Timeline Mouse Scrolling "Horizontal": the wheel moves the Timeline
/// sideways and Cmd + wheel moves the tracks.
#[test]
fn the_mouse_scrolling_setting_swaps_wheel_and_cmd_wheel() {
    let mut d = Driver::tall();
    assert_eq!(d.app().session.prefs.timeline.mouse_scrolling, "horizontal", "regular scrolling moves the Timeline in time by default");
    d.wheel(0.2, 0.0, -100.0, none());
    assert_eq!(d.view(), (6.0, 50.0, 0.0, 0.0));
    d.wheel(0.2, 0.0, 40.0, json!({"command": true}));
    assert_eq!(d.view(), (6.0, 50.0, 40.0, 0.0));
    d.wheel(0.2, 0.0, 20.0, json!({"alt": true}));
    assert!((d.view().1 - 60.0).abs() < 1e-6, "Option + wheel zooms either way");

    let mut vertical = Driver::tall();
    vertical.app().session.prefs.timeline.mouse_scrolling = "vertical".into();
    vertical.wheel(0.2, 0.0, 40.0, none());
    assert_eq!(vertical.view(), (4.0, 50.0, 40.0, 0.0), "choosing vertical scrolling still moves only the video rows");
    vertical.wheel(0.2, 0.0, -100.0, json!({"command": true}));
    assert_eq!(vertical.view(), (6.0, 50.0, 40.0, 0.0), "Cmd+wheel still moves the Timeline when the preference is vertical");
}

#[test]
fn horizontal_cmd_wheel_uses_the_selected_component_to_scroll_tracks() {
    let mut d = Driver::tall();
    d.app().session.prefs.timeline.mouse_scrolling = "horizontal".into();
    d.wheel(0.2, 40.0, 0.0, json!({"command": true}));
    assert_eq!(d.view(), (4.0, 50.0, 40.0, 0.0), "the horizontal component moves video tracks when Cmd+wheel is assigned to track scrolling");
}

#[test]
fn alt_horizontal_wheel_with_vertical_drift_scrolls_time_without_zooming() {
    let mut d = Driver::tall();
    d.wheel(0.2, -50.0, 5.0, json!({"alt": true}));
    assert_eq!(d.view(), (5.0, 50.0, 0.0, 0.0), "Alt plus a mostly horizontal gesture scrolls time despite vertical drift, without zooming");

    let mut horizontal_only = Driver::tall();
    horizontal_only.wheel(0.2, -50.0, 0.0, json!({"alt": true}));
    assert_eq!(horizontal_only.view(), (5.0, 50.0, 0.0, 0.0), "horizontal-only Alt gesture scrolls time without zooming");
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

/// The view cannot leave the Timeline: scrolled 39 minutes past a 26 second sequence, nothing was
/// in view and the scroll bar's thumb sat at the right end whatever was done to it.
#[test]
fn the_view_stops_ten_minutes_past_the_end_of_the_sequence() {
    let mut d = Driver::tall();
    d.app().session.prefs.timeline.mouse_scrolling = "vertical".into();
    let seconds = d.seconds();
    let width = d.rect("timeline.tracks")[2];
    assert_eq!(timeline_extent(seconds), seconds + 600.0);
    let limit = max_scroll(seconds, width, 50.0);
    assert!((limit - (seconds + 600.0 - width as f64 / 50.0)).abs() < 1e-9);
    // by the wheel
    d.wheel(0.2, 0.0, -1e7, json!({"command": true}));
    assert!((d.view().0 - limit).abs() < 1e-6, "{} vs {limit}", d.view().0);
    d.wheel(0.2, 0.0, -500.0, json!({"command": true}));
    assert!((d.view().0 - limit).abs() < 1e-6);
    // by anything else that moves the view (a script here: the state that was reported stuck)
    d.ok("ui.set", json!({"timeline": {"pps": 2.9863201066269047, "scroll": 2325.538505030118}}));
    d.frames(4);
    let (scroll, pps, ..) = d.view();
    assert!((scroll - max_scroll(seconds, width, pps)).abs() < 1e-6 && scroll < 400.0, "{scroll}");
    // zoomed out until the whole Timeline is in view, there is nowhere to scroll to
    d.ok("ui.set", json!({"timeline": {"pps": 0.5, "scroll": 50.0}}));
    d.frames(4);
    assert_eq!(d.view().0, 0.0);
    // numbers that are not numbers do no harm
    d.app().ui.timeline.target_scroll = f64::NAN;
    d.app().ui.timeline.scroll = f64::INFINITY;
    d.frames(3);
    assert_eq!(d.view().0, 0.0);
}

/// Zooming out stops where the whole extent (the sequence and ten minutes) is in the view, however
/// far the wheel or a script asks.
#[test]
fn zooming_out_stops_where_the_whole_timeline_is_in_view() {
    let mut d = Driver::tall();
    let seconds = d.seconds();
    let width = d.rect("timeline.tracks")[2] as f64;
    let floor = width / timeline_extent(seconds);
    for _ in 0..20 {
        d.wheel(0.2, 0.0, -200.0, json!({"alt": true}));
    }
    let (scroll, pps, ..) = d.view();
    assert!((pps - floor).abs() < floor * 0.01, "the wheel zoomed to {pps}, the whole extent is {floor}");
    assert_eq!(scroll, 0.0);
    // a script's zoom is held to the same limit
    d.ok("ui.set", json!({"timeline": {"pps": 0.05, "scroll": 0.0}}));
    d.frames(6);
    let (_, pps, ..) = d.view();
    assert!((pps - floor).abs() < floor * 0.01, "a script zoomed to {pps}");
    // and zooming back in works from there
    d.wheel(0.2, 0.0, 20.0, json!({"alt": true}));
    assert!(d.view().1 > pps * 1.1);
}

/// A sequence longer than twenty view widths in seconds (the view is about a thousand points here) still zooms out until all of it is in view.
#[test]
fn a_twelve_hour_sequence_zooms_out_until_it_is_all_in_view() {
    let mut d = Driver::tall();
    let (item, duration) = {
        let it = d.app().session.active_sequence().expect("sequence").video_tracks[0].items.first().expect("a clip");
        (it.item.0, it.duration.0)
    };
    let twelve_hours = 12 * 3600 * 254_016_000_000_i64;
    d.exec("timeline.place", json!({"item": item, "track": "V2", "time": twelve_hours, "sourceIn": 0, "duration": duration, "audio": false}));
    d.frames(4);
    let width = d.rect("timeline.tracks")[2] as f64;
    let floor = width / timeline_extent(d.seconds());
    assert!(floor < 0.05, "the test needs a floor under 0.05, got {floor}");
    for _ in 0..40 {
        d.wheel(0.2, 0.0, -200.0, json!({"alt": true}));
    }
    let (scroll, pps, ..) = d.view();
    assert!((pps - floor).abs() < floor * 0.01, "the wheel zoomed to {pps}, the whole extent is {floor}");
    assert_eq!(scroll, 0.0);
    // the Zoom Out command stops at the same place
    for _ in 0..40 {
        d.menu_command("view.zoomOut", json!({}));
        d.frames(2);
    }
    let (_, pps, ..) = d.view();
    assert!((pps - floor).abs() < floor * 0.01, "view.zoomOut zoomed to {pps}, the whole extent is {floor}");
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

/// The zoom bar with the view at the start: the thumb at the left end of the track. Returns the
/// thumb (x, y, width, height), the track, and the y of the bar's middle.
fn zoom_bar_at_start(d: &mut Driver) -> ([f32; 4], [f32; 4], f32) {
    d.ok("ui.set", json!({"timeline": {"scroll": 0.0}}));
    d.frames(3);
    let (thumb, track) = (d.rect("timeline.zoomBar"), d.rect("timeline.zoomBar.track"));
    (thumb, track, thumb[1] + thumb[3] / 2.0)
}

/// The zoom bar's circular end handles zoom, so the pointer over one shows a pointing hand; the
/// middle of the thumb scrolls and the bar beside it jumps, which keep the normal pointer.
#[test]
fn zoom_bar_handles_show_the_pointing_hand_on_hover() {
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

/// A handle drag goes on whatever the pointer is over: it zooms from anywhere, so the hand stays
/// while the pointer is off the bar, over the tracks, and goes when the button is released.
#[test]
fn zoom_bar_handle_drag_keeps_the_pointing_hand_off_the_bar() {
    let mut d = Driver::tall();
    let (thumb, _, y) = zoom_bar_at_start(&mut d);
    let handle = thumb[0] + thumb[2] - 3.0;
    let before = d.app().ui.timeline.target_pps;
    d.press(handle, y);
    d.move_to(handle + 40.0, y);
    let after = d.app().ui.timeline.target_pps;
    assert!(after < before, "the right handle dragged right zooms out: {before} -> {after}");
    assert_eq!(d.cursor(), CursorIcon::PointingHand, "dragging along the bar");
    d.move_to(handle + 40.0, y - 300.0);
    assert_eq!(d.cursor(), CursorIcon::PointingHand, "dragging over the tracks");
    d.release(handle + 40.0, y - 300.0);
    assert_eq!(d.cursor(), CursorIcon::Default, "button released, pointer over the tracks");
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

/// Show Video Thumbnails ▸ Continuous asks for frames across each video clip, not only its head;
/// `ui.set` switches the mode (and Off) and refuses an unknown one.
#[test]
fn continuous_video_thumbnails_ask_for_frames_across_each_clip() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"timeline": {"thumbnails": "head", "pps": 50.0, "scroll": 0.0}}));
    d.view();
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

#[test]
fn home_and_end_bring_the_playhead_into_view() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"timeline": {"pps": 400.0, "scroll": 3.0}}));
    d.frames(3);
    d.menu_command("playhead.start", json!({}));
    d.frames(3);
    assert_eq!(d.app().ui.timeline.target_scroll, 0.0, "Home scrolls back to the start");
    d.menu_command("playhead.end", json!({}));
    d.frames(3);
    let end = d.app().session.playhead().seconds();
    let v = &d.app().ui.timeline;
    let width = 1600.0 / v.pps;
    assert!(v.target_scroll > 3.0 && v.target_scroll <= end && end - v.target_scroll < width, "End shows the playhead: scroll {} end {end}", v.target_scroll);
}

fn repeated_endpoint_navigation_reveals_the_same_playhead(use_keys: bool) {
    let mut d = Driver::demo();
    let project = d.app().session.project.clone();
    let undo = d.app().session.history.undo.len();
    for (command, key, manual_scroll) in [("playhead.start", "Home", 5.0), ("playhead.end", "End", 0.0)] {
        d.menu_command(command, json!({}));
        d.frames(3);
        let playhead = d.app().session.playhead();
        d.ok("ui.set", json!({"timeline": {"pps": 400.0, "scroll": manual_scroll}}));
        d.frames(3);
        assert_eq!(d.view().0, manual_scroll, "manual browsing is allowed while stopped");
        if use_keys {
            d.ok("ui.key", json!({"key": key}));
        } else {
            d.menu_command(command, json!({}));
        }
        d.frames(3);
        let (scroll, pps, ..) = d.view();
        let x = (playhead.seconds() - scroll) * pps;
        let width = f64::from(d.app().last_timeline_width);
        assert!((0.0..=width).contains(&x), "{key} reveals an unchanged playhead: x={x}, width={width}, scroll={scroll}");
        assert_eq!(d.app().session.playhead(), playhead);
        assert!(std::sync::Arc::ptr_eq(&project, &d.app().session.project));
        assert_eq!(d.app().session.history.undo.len(), undo);
        // An explicit navigation must not turn later manual browsing into continuous following.
        d.ok("ui.set", json!({"timeline": {"scroll": manual_scroll}}));
        d.frames(3);
        assert_eq!(d.view().0, manual_scroll);
    }
}

#[test]
fn repeated_home_and_end_keys_reveal_a_playhead_already_at_the_endpoint() {
    repeated_endpoint_navigation_reveals_the_same_playhead(true);
}

#[test]
fn repeated_start_and_end_commands_reveal_a_playhead_already_at_the_endpoint() {
    repeated_endpoint_navigation_reveals_the_same_playhead(false);
}

/// #2325: Settings ▸ Appearance ▸ "Animate zoom, scrolling and menus" off makes a zoom and a
/// scroll land in one frame, and egui's fades (menus, collapsing sections, tooltips) instant.
#[test]
fn turning_animations_off_zooms_and_scrolls_in_one_step() {
    let mut d = Driver::tall();
    let animation_time = |d: &mut Driver| d.harness.ctx.global_style().animation_time;
    assert!(animation_time(&mut d) > 0.0, "animated by default");
    // animated: one frame later the zoom is on its way, not there
    let v = &mut d.app().ui.timeline;
    v.target_pps = 200.0;
    v.target_scroll = 8.0;
    d.frames(1);
    let v = &d.app().ui.timeline;
    assert!(v.pps > 50.0 && v.pps < 200.0 && v.scroll < 8.0, "eased: {} {}", v.pps, v.scroll);
    assert_eq!(d.view(), (8.0, 200.0, 0.0, 0.0));
    d.exec("prefs.set", json!({"key": "appearance.animations", "value": false}));
    d.frames(2);
    assert_eq!(animation_time(&mut d), 0.0);
    let v = &mut d.app().ui.timeline;
    v.target_pps = 50.0;
    v.target_scroll = 3.0;
    d.frames(1);
    let v = &d.app().ui.timeline;
    assert_eq!((v.pps, v.scroll), (50.0, 3.0), "in one step");
    // and back on
    d.exec("prefs.set", json!({"key": "appearance.animations", "value": true}));
    d.frames(2);
    assert!(animation_time(&mut d) > 0.0);
}

#[test]
fn timeline_wheel_actions_follow_the_active_controls_bindings() {
    let mut d = Driver::tall();
    d.ok("ui.set", json!({"timeline": {"scroll": 30.0, "pps": 50.0, "videoTrackHeight": 100.0, "audioTrackHeight": 100.0}}));
    d.frames(4);

    d.harness.state_mut().session.shortcuts.set_gesture("timeline.fastScroll", "Alt + Shift + Scroll").unwrap();
    let scroll_before = d.app().ui.timeline.target_scroll;
    d.wheel(0.5, 0.0, 120.0, json!({"alt": true, "shift": true}));
    assert!(d.app().ui.timeline.target_scroll < scroll_before - 1.0, "the active Fast Timeline Scroll binding speeds up horizontal scrolling");

    d.harness.state_mut().session.shortcuts.set_gesture("timeline.adjustTrackHeight", "Ctrl + Alt + Shift + Scroll").unwrap();
    let (video_before, audio_before) = (d.app().ui.timeline.video_track_h, d.app().ui.timeline.audio_track_h);
    d.wheel(0.2, 0.0, 120.0, json!({"ctrl": true, "alt": true, "shift": true}));
    assert!(d.app().ui.timeline.video_track_h < video_before, "the active Adjust Track Height binding resizes the video tracks vertically");
    assert_eq!(d.app().ui.timeline.audio_track_h, audio_before, "the matching gesture only resizes the side under the pointer");

    d.harness.state_mut().session.shortcuts.set_gesture("timeline.scrollTrackRows", "Ctrl + Alt + Scroll").unwrap();
    let (_, _, video_scroll_before, audio_scroll_before) = d.view();
    d.wheel(0.2, 0.0, 120.0, json!({"ctrl": true, "alt": true}));
    let (_, _, video_scroll_after, audio_scroll_after) = d.view();
    assert!(video_scroll_after > video_scroll_before, "the active Scroll Track Rows binding scrolls rows under the pointer");
    assert_eq!(audio_scroll_after, audio_scroll_before, "video row scrolling leaves the audio side alone");

    d.harness.state_mut().session.shortcuts.clear("timeline.adjustTrackHeight", None, None).unwrap();
    d.harness.state_mut().session.shortcuts.set_gesture("timeline.zoomScroll", "Ctrl + Alt + Shift + Scroll").unwrap();
    let pps_before = d.app().ui.timeline.target_pps;
    d.wheel(0.5, 0.0, 120.0, json!({"ctrl": true, "alt": true, "shift": true}));
    assert!(d.app().ui.timeline.target_pps > pps_before, "the active Timeline Zoom binding zooms the time view");
}

#[test]
fn inverted_shift_scroll_changes_video_and_audio_track_heights_in_the_same_direction() {
    let mut d = Driver::tall();
    d.ok("ui.set", json!({"timeline": {"videoTrackHeight": 100.0, "audioTrackHeight": 100.0}}));
    d.harness.state_mut().session.state.timeline_ui.inverted_controls = false;
    d.frames(3);

    assert_eq!(d.app().session.shortcuts.primary("timeline.adjustTrackHeight").as_deref(), Some("Shift+Scroll"));
    let shift = json!({"shift": true});
    let (video_before, audio_before) = (d.app().ui.timeline.video_track_h, d.app().ui.timeline.audio_track_h);
    d.wheel(0.2, 0.0, 120.0, shift.clone());
    let video_normal = d.app().ui.timeline.video_track_h;
    assert!(video_normal < video_before, "non-inverted Shift+Scroll moves video height the expected way: {video_before} -> {video_normal}");
    d.wheel(0.8, 0.0, 120.0, shift.clone());
    let audio_normal = d.app().ui.timeline.audio_track_h;
    assert!(audio_normal < audio_before, "non-inverted Shift+Scroll must move audio height the same way: {audio_before} -> {audio_normal}");

    d.harness.state_mut().session.state.timeline_ui.inverted_controls = true;
    d.ok("ui.set", json!({"timeline": {"videoTrackHeight": 100.0, "audioTrackHeight": 100.0}}));
    d.frames(2);
    let (video_inverted_before, audio_inverted_before) = (d.app().ui.timeline.video_track_h, d.app().ui.timeline.audio_track_h);
    d.wheel(0.2, 0.0, 120.0, shift.clone());
    let video_inverted = d.app().ui.timeline.video_track_h;
    assert!(video_inverted > video_inverted_before, "Inverted Scrolling reverses video height direction");
    d.wheel(0.8, 0.0, 120.0, shift);
    let audio_inverted = d.app().ui.timeline.audio_track_h;
    assert!(audio_inverted > audio_inverted_before, "Inverted Scrolling reverses audio height direction too");
}

#[test]
fn inverted_ctrl_scroll_reverses_the_expected_direction_on_each_track_side() {
    let mut d = Driver::tall();
    d.harness.state_mut().ui.timeline.v_scroll = 60.0;
    d.harness.state_mut().ui.timeline.a_scroll = 60.0;
    d.harness.state_mut().session.state.timeline_ui.inverted_controls = false;
    d.frames(3);

    let (_, _, video_before, audio_before) = d.view();
    d.wheel(0.2, 0.0, 120.0, json!({"ctrl": true}));
    let (_, _, video_normal, _) = d.view();
    assert!(video_normal > video_before, "non-inverted Ctrl+Scroll moves video rows forward: {video_before} -> {video_normal}");
    d.wheel(0.8, 0.0, 120.0, json!({"ctrl": true}));
    let (_, _, _, audio_normal) = d.view();
    assert!(audio_normal < audio_before, "non-inverted Ctrl+Scroll moves audio rows in their expected direction: {audio_before} -> {audio_normal}");

    d.harness.state_mut().session.state.timeline_ui.inverted_controls = true;
    d.harness.state_mut().ui.timeline.v_scroll = 60.0;
    d.harness.state_mut().ui.timeline.a_scroll = 60.0;
    d.frames(2);
    let (_, _, video_inverted_before, _) = d.view();
    d.wheel(0.2, 0.0, 120.0, json!({"ctrl": true}));
    let (_, _, video_inverted, _) = d.view();
    assert!(video_inverted < video_inverted_before, "Inverted Scrolling reverses video row movement");
    let (_, _, _, audio_inverted_before) = d.view();
    d.wheel(0.8, 0.0, 120.0, json!({"ctrl": true}));
    let (_, _, _, audio_inverted) = d.view();
    assert!(audio_inverted > audio_inverted_before, "Inverted Scrolling reverses audio row movement too");
}
