//! Headless UI tests of changing track heights by dragging the lines between track headers,
//! including the outer edges: the top of the highest video track and the bottom of the last audio
//! track.

use crate::support::{Drive, Launch, builder, demo_session, driver, screenshot};
use filmcraft_ui_egui::FilmcraftApp;
use serde_json::json;

driver!(Driver);

impl Driver {
    fn demo() -> Self {
        let mut d = Driver::open(demo_session(), builder().with_size(egui::vec2(1600.0, 1400.0)));
        // short enough that every track is in view, with empty space above and below them
        d.ok("ui.set", json!({"timeline": {"videoTrackHeight": 24.0, "audioTrackHeight": 24.0}}));
        d.frames(3);
        d
    }

    fn app(&self) -> &FilmcraftApp {
        self.harness.state()
    }

    fn heights(&self) -> (f32, f32) {
        let v = &self.app().ui.timeline;
        (v.video_track_h, v.audio_track_h)
    }

    /// Drag from the middle of the element `id` by `dy` points.
    fn drag(&mut self, id: &str, fy: f32, dy: f32) {
        let v = self.ok("ui.elements", json!({"prefix": id}));
        let e = v.as_array().unwrap().iter().find(|e| e["id"] == json!(id)).unwrap_or_else(|| panic!("no element {id}")).clone();
        let r: Vec<f32> = e["rect"].as_array().unwrap().iter().map(|n| n.as_f64().unwrap() as f32).collect();
        let (x, y) = (r[0] + r[2] / 2.0, r[1] + r[3] * fy);
        self.ok("ui.drag", json!({"from": {"x": x, "y": y}, "to": {"x": x, "y": y + dy}}));
        self.frames(3);
    }

    fn labels(&self) -> (String, String) {
        let seq = self.app().session.active_sequence().unwrap();
        (format!("V{}", seq.video_tracks.len()), format!("A{}", seq.audio_tracks.len()))
    }

    fn add_many_tracks(&mut self, count: usize) {
        self.harness.state_mut().session.execute("sequence.addTracks", json!({"video": count, "audio": count})).expect("add regression tracks");
        self.frames(4);
    }

    fn pointer_event(&mut self, event: egui::Event) {
        self.harness.input_mut().events.push(event);
        self.frames(1);
    }

    /// Deliver only the physical pointer position. Windows can apply the requested cursor warp
    /// without reporting a matching PointerMoved(pin) event to egui.
    fn pinned_motion(&mut self, pin: egui::Pos2, delta: egui::Vec2) {
        let _ = pin;
        self.harness.input_mut().events.push(egui::Event::PointerMoved(pin + delta));
        self.frames(1);
    }
}

#[test]
fn the_top_edge_of_the_highest_video_track_resizes_the_video_tracks() {
    let mut d = Driver::demo();
    let (v0, a0) = d.heights();
    // drag the top slider end inward to make the video tracks taller
    d.drag("timeline.trackSlider.video.topCircle", 0.5, 15.0);
    let (v1, a1) = d.heights();
    assert!(v1 > v0 + 5.0, "video tracks grow: {v0} -> {v1}");
    assert_eq!(a1, a0, "audio tracks are left alone");
    // and back outward makes them shorter again
    d.drag("timeline.trackSlider.video.topCircle", 0.5, -15.0);
    assert!(d.heights().0 < v1 - 5.0);
    assert!((d.heights().0 - v0).abs() < 5.0, "returning the slider restores its starting height");
}

#[test]
fn the_bottom_edge_of_the_last_audio_track_resizes_the_audio_tracks_from_either_side_of_the_line() {
    let mut d = Driver::demo();
    let (v0, a0) = d.heights();
    // Pull the bottom slider end inward to make the audio tracks taller.
    d.drag("timeline.trackSlider.audio.bottomCircle", 0.5, -15.0);
    let (v1, a1) = d.heights();
    assert!(a1 > a0 + 5.0, "audio tracks grow: {a0} -> {a1}");
    assert_eq!(v1, v0, "video tracks are left alone");
    // and back outward to make them shorter again
    d.drag("timeline.trackSlider.audio.bottomCircle", 0.5, 15.0);
    assert!(d.heights().1 < a1 - 5.0);
}

#[test]
fn shift_scroll_changes_only_the_track_height_under_the_pointer() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"timeline": {"videoTrackHeight": 100.0, "audioTrackHeight": 100.0}}));
    d.frames(3);
    let shift = json!({"shift": true});
    assert_eq!(d.app().session.shortcuts.primary("timeline.adjustTrackHeight").as_deref(), Some("Shift+Scroll"));
    assert!(
        d.app().session.state.timeline_ui.timeline_control_bindings[0].is_empty(),
        "the app default must work without manually populating legacy slider settings"
    );
    let (video_before, audio_before) = d.heights();
    let (scroll_before, pps_before) = (d.app().ui.timeline.target_scroll, d.app().ui.timeline.target_pps);
    d.ok("ui.scroll", json!({"id": "timeline.tracks", "fx": 0.5, "fy": 0.2, "dy": 120.0, "modifiers": shift.clone()}));
    d.frames(3);
    let (video_after, audio_after) = d.heights();
    assert!(video_after < video_before, "Shift+Scroll over the video tracks changes only video height: {video_before} -> {video_after}");
    assert_eq!(audio_after, audio_before, "video height adjustment leaves audio height unchanged");
    assert_eq!(d.app().ui.timeline.target_scroll, scroll_before, "adjusting track height does not pan the timeline horizontally");
    assert_eq!(d.app().ui.timeline.target_pps, pps_before, "adjusting track height does not zoom the timeline horizontally");

    d.ok("ui.scroll", json!({"id": "timeline.tracks", "fx": 0.5, "fy": 0.8, "dx": 120.0, "dy": 0.0, "modifiers": shift}));
    d.frames(3);
    let (video_final, audio_final) = d.heights();
    assert_eq!(video_final, video_after, "audio height adjustment leaves video height unchanged");
    assert!(audio_final < audio_after, "Shift+horizontal-wheel over the audio tracks still adjusts vertical track height: {audio_after} -> {audio_final}");
    assert_eq!(d.app().ui.timeline.target_scroll, scroll_before, "adjusting audio height does not pan the timeline horizontally");
    assert_eq!(d.app().ui.timeline.target_pps, pps_before, "adjusting audio height does not zoom the timeline horizontally");
}

#[test]
fn track_slider_edges_keep_the_runtime_pointer_cursor() {
    for (slider, edge) in [("video", "topCircle"), ("video", "bottomCircle"), ("audio", "topCircle"), ("audio", "bottomCircle")] {
        let mut d = Driver::demo();
        let handle = rect_of(&mut d, &format!("timeline.trackSlider.{slider}.{edge}"));
        d.pointer_event(egui::Event::PointerMoved(handle.center()));
        assert_eq!(d.harness.output().platform_output.cursor_icon, egui::CursorIcon::PointingHand, "{slider} {edge} requests a pointer cursor");
        assert_eq!(
            craft_ui::runtime::cursor::current(&d.harness.ctx),
            Some(craft_behavior::Cursor::System(craft_behavior::CursorIcon::PointingHand)),
            "{slider} {edge} wins the runtime cursor arbitration"
        );
    }
}

#[test]
fn shift_drag_hides_the_track_slider_cursor_while_track_height_changes() {
    let mut d = Driver::demo();
    d.harness.state_mut().session.state.timeline_ui.track_control_alternate_drag_speed = "Shift + Drag".into();
    let handle = rect_of(&mut d, "timeline.trackSlider.video.topCircle");
    let start_height = d.heights().0;
    let start = handle.center();
    d.pointer_event(egui::Event::PointerMoved(start));
    d.pointer_event(egui::Event::PointerButton { pos: start, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
    d.harness.input_mut().events.push(egui::Event::ModifiersChanged(egui::Modifiers::SHIFT));
    let pin = start + egui::vec2(0.0, 8.0);
    d.harness.input_mut().events.push(egui::Event::PointerMoved(pin));
    d.frames(1);

    assert!(d.app().tl.zoombar_cursor_lock.is_some(), "the active drag keeps its cursor capture pin");
    let moved = pin + egui::vec2(0.0, 40.0);
    d.harness.input_mut().events.push(egui::Event::PointerMoved(moved));
    d.frames(1);
    assert_eq!(d.harness.output().platform_output.cursor_icon, egui::CursorIcon::None, "the runtime hides the system pointer for the active Shift drag");
    assert!(d.harness.output().platform_output.cursor_image.is_none(), "the hidden runtime cursor does not depend on a custom bitmap");
    let expanded_height = d.heights().0;
    assert!(expanded_height > start_height + 0.5, "the video tracks resize while the pointer is hidden: {start_height} -> {expanded_height}");

    // Reverse the same physical distance from the active pin. The original press pixel is 8
    // points above the pin, so returning to `start` would test only a small partial reversal.
    let back = pin - egui::vec2(0.0, 40.0);
    d.harness.input_mut().events.push(egui::Event::PointerMoved(back));
    d.frames(1);
    let returned_height = d.heights().0;
    assert!(returned_height < expanded_height - 0.5, "moving back reverses the hidden-cursor track drag: {expanded_height} -> {returned_height}");
    assert!(
        (returned_height - start_height).abs() < 0.5,
        "moving back to the original pointer point restores track height: {start_height} -> {returned_height}"
    );

    d.harness.input_mut().events.push(egui::Event::ModifiersChanged(egui::Modifiers::default()));
    d.harness.input_mut().events.push(egui::Event::PointerButton {
        pos: pin,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: Default::default(),
    });
    d.frames(2);
    assert!(d.app().tl.zoombar_cursor_lock.is_none(), "releasing the drag relinquishes cursor capture");
}

#[test]
fn shift_drag_reverses_the_audio_track_slider_with_the_cursor_hidden() {
    let mut d = Driver::demo();
    d.harness.state_mut().session.state.timeline_ui.track_control_alternate_drag_speed = "Shift + Drag".into();
    let handle = rect_of(&mut d, "timeline.trackSlider.audio.bottomCircle");
    let start_height = d.heights().1;
    let start = handle.center();
    d.pointer_event(egui::Event::PointerMoved(start));
    d.pointer_event(egui::Event::PointerButton { pos: start, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
    d.harness.input_mut().events.push(egui::Event::ModifiersChanged(egui::Modifiers::SHIFT));
    let pin = start + egui::vec2(0.0, 8.0);
    d.harness.input_mut().events.push(egui::Event::PointerMoved(pin));
    d.frames(1);

    d.pinned_motion(pin, egui::vec2(0.0, -32.0));
    let expanded_height = d.heights().1;
    assert_eq!(d.harness.output().platform_output.cursor_icon, egui::CursorIcon::None, "the audio slider hides the pointer during alternate drag");
    assert!(expanded_height > start_height + 0.5, "the audio tracks resize while the pointer is hidden: {start_height} -> {expanded_height}");

    d.pinned_motion(pin, egui::vec2(0.0, 32.0));
    let returned_height = d.heights().1;
    assert!(returned_height < expanded_height - 0.5, "moving back reverses the hidden-cursor audio drag: {expanded_height} -> {returned_height}");
    assert!((returned_height - start_height).abs() < 0.5, "returning the pointer restores audio track height: {start_height} -> {returned_height}");

    d.harness.input_mut().events.push(egui::Event::ModifiersChanged(egui::Modifiers::default()));
    d.harness.input_mut().events.push(egui::Event::PointerButton {
        pos: start,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: Default::default(),
    });
    d.frames(2);
    assert!(d.app().tl.zoombar_cursor_lock.is_none(), "releasing the audio drag relinquishes cursor capture");
}

pub(super) fn alternate_speed_middle_drag_moves_both_track_views_forward_and_back() {
    for slider in ["video", "audio"] {
        let mut d = Driver::demo();
        d.add_many_tracks(24);
        {
            let app = d.harness.state_mut();
            app.session.state.timeline_ui.track_control_alternate_drag_speed = "Shift + Drag".into();
            app.ui.timeline.video_track_h = 100.0;
            app.ui.timeline.audio_track_h = 100.0;
            app.ui.timeline.v_scroll = 1000.0;
            app.ui.timeline.a_scroll = 1000.0;
        }
        d.frames(4);

        let slider_id = format!("timeline.trackSlider.{slider}");
        let slider_rect = rect_of(&mut d, &slider_id);
        let rail_rect = rect_of(&mut d, &format!("{slider_id}.track"));
        let start = slider_rect.center();
        d.harness.input_mut().events.extend([
            egui::Event::PointerMoved(start),
            egui::Event::ModifiersChanged(egui::Modifiers::SHIFT),
            egui::Event::PointerButton { pos: start, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::SHIFT },
        ]);
        d.frames(1);
        let pin = start + egui::vec2(0.0, 8.0);
        d.harness.input_mut().events.push(egui::Event::PointerMoved(pin));
        d.frames(1);
        assert!(d.app().tl.zoombar_cursor_lock.is_some(), "the {slider} alternate-speed drag captures the cursor");
        let start_scroll = if slider == "video" { d.app().ui.timeline.v_scroll } else { d.app().ui.timeline.a_scroll };

        // Start each middle drag from the center of its rail, then sweep to the opposite end.
        // Video's rail is inverted; audio's is not.
        let forward_y = if slider == "video" { rail_rect.top() + 1.0 } else { rail_rect.bottom() - 1.0 };
        let forward_delta = forward_y - pin.y;
        let steps = (forward_delta.abs() / 10.0).ceil().max(1.0) as usize;
        let step_dy = forward_delta / steps as f32;
        let mut previous_scroll = start_scroll;
        let mut previous_thumb_y = slider_rect.center().y;
        for step in 0..steps {
            // The mouse makes a short physical movement from the fixed pin. The window may repaint
            // once before it reports the cursor warp, so test both zero-input frames separately.
            d.pinned_motion(pin, egui::vec2(0.0, step_dy));
            let current_scroll = if slider == "video" { d.app().ui.timeline.v_scroll } else { d.app().ui.timeline.a_scroll };
            let current_thumb = rect_of(&mut d, &slider_id);
            assert!(d.app().tl.track_slider_dragging, "the {slider} middle drag stays captured at step {step}");
            assert!(current_scroll > previous_scroll - 0.1, "the {slider} scroll moves toward the opposite rail end: {previous_scroll} -> {current_scroll}");
            assert!(
                (current_thumb.center().y - previous_thumb_y) * forward_delta >= -0.1,
                "the {slider} thumb follows each physical movement toward its opposite edge: {previous_thumb_y} -> {}",
                current_thumb.center().y
            );
            previous_scroll = current_scroll;
            previous_thumb_y = current_thumb.center().y;
            d.frames(1);
            let idle_scroll = if slider == "video" { d.app().ui.timeline.v_scroll } else { d.app().ui.timeline.a_scroll };
            assert!((idle_scroll - current_scroll).abs() < 0.1, "idle frame {step} reapplied old {slider} mouse motion");
            if step % 2 == 1 {
                d.harness.input_mut().events.push(egui::Event::PointerMoved(pin));
                d.frames(1);
                assert!(d.app().tl.track_slider_dragging, "the {slider} drag survives reported warp frame {step}");
                let warp_scroll = if slider == "video" { d.app().ui.timeline.v_scroll } else { d.app().ui.timeline.a_scroll };
                assert!((warp_scroll - current_scroll).abs() < 0.1, "reported warp frame {step} changed the {slider} viewport");
            }
        }
        let moved_scroll = if slider == "video" { d.app().ui.timeline.v_scroll } else { d.app().ui.timeline.a_scroll };
        let moved_thumb = rect_of(&mut d, &slider_id);
        assert_eq!(d.harness.output().platform_output.cursor_icon, egui::CursorIcon::None, "the {slider} middle drag hides the cursor");
        assert!((moved_scroll - start_scroll).abs() > 0.1, "the {slider} middle drag moves its view: {start_scroll} -> {moved_scroll}");
        assert!(
            (moved_thumb.center().y - slider_rect.center().y).abs() > 0.1,
            "the visible {slider} thumb follows the hidden pointer: {:?} -> {:?}",
            slider_rect,
            moved_thumb
        );
        assert!(
            (moved_thumb.center().y - slider_rect.center().y).abs() < forward_delta.abs(),
            "the {slider} thumb moves less than the cumulative mouse travel during Alternate Drag Speed: {} points vs {} points",
            (moved_thumb.center().y - slider_rect.center().y).abs(),
            forward_delta.abs()
        );

        // Return along the same path, again separating each movement from its idle and warp
        // frames. A stationary cursor must not replay the preceding step.
        let mut previous_scroll = moved_scroll;
        let mut previous_thumb_y = moved_thumb.center().y;
        for step in 0..steps {
            d.pinned_motion(pin, egui::vec2(0.0, -step_dy));
            let current_scroll = if slider == "video" { d.app().ui.timeline.v_scroll } else { d.app().ui.timeline.a_scroll };
            let current_thumb = rect_of(&mut d, &slider_id);
            assert!(current_scroll < previous_scroll + 0.1, "the {slider} return drag reverses the viewport: {previous_scroll} -> {current_scroll}");
            assert!(
                (current_thumb.center().y - previous_thumb_y) * forward_delta <= 0.1,
                "the {slider} thumb reverses toward its starting edge: {previous_thumb_y} -> {}",
                current_thumb.center().y
            );
            previous_scroll = current_scroll;
            previous_thumb_y = current_thumb.center().y;
            d.frames(1);
            let idle_scroll = if slider == "video" { d.app().ui.timeline.v_scroll } else { d.app().ui.timeline.a_scroll };
            assert!((idle_scroll - current_scroll).abs() < 0.1, "idle return frame {step} replayed old {slider} mouse motion");
            if step % 2 == 1 {
                d.harness.input_mut().events.push(egui::Event::PointerMoved(pin));
                d.frames(1);
                assert!(d.app().tl.track_slider_dragging, "the {slider} return drag survives reported warp frame {step}");
                let warp_scroll = if slider == "video" { d.app().ui.timeline.v_scroll } else { d.app().ui.timeline.a_scroll };
                assert!((warp_scroll - current_scroll).abs() < 0.1, "return reported warp frame {step} changed the {slider} viewport");
            }
        }
        let back = egui::pos2(pin.x, pin.y);
        let returned_scroll = if slider == "video" { d.app().ui.timeline.v_scroll } else { d.app().ui.timeline.a_scroll };
        let returned_thumb = rect_of(&mut d, &slider_id);
        assert!(
            (returned_scroll - start_scroll).abs() < 0.1,
            "dragging back to the opposite end restores the {slider} view: {start_scroll} -> {returned_scroll}"
        );
        assert!(
            (returned_thumb.center().y - slider_rect.center().y).abs() < 1.0,
            "dragging back restores the {slider} thumb: {:?} -> {:?}",
            slider_rect,
            returned_thumb
        );

        d.harness.input_mut().events.push(egui::Event::ModifiersChanged(egui::Modifiers::default()));
        d.harness.input_mut().events.push(egui::Event::PointerButton {
            pos: back,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::default(),
        });
        d.frames(2);
        assert!(d.app().tl.zoombar_cursor_lock.is_none(), "releasing the {slider} drag releases its cursor pin");
    }
}

#[test]
fn track_slider_shift_drag_uses_its_alternate_speed_setting() {
    fn height_change(track_speed: f64) -> f32 {
        let mut d = Driver::demo();
        {
            let settings = &mut d.harness.state_mut().session.state.timeline_ui;
            settings.track_slider_shift_drag_speed = track_speed;
            settings.track_control_alternate_drag_speed = "Shift + Drag".into();
        }
        let handle = rect_of(&mut d, "timeline.trackSlider.video.topCircle");
        let start_height = d.heights().0;
        let start = handle.center();
        d.pointer_event(egui::Event::PointerMoved(start));
        d.pointer_event(egui::Event::PointerButton { pos: start, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
        d.harness.input_mut().events.push(egui::Event::ModifiersChanged(egui::Modifiers::SHIFT));
        let pin = start + egui::vec2(0.0, 8.0);
        d.harness.input_mut().events.push(egui::Event::PointerMoved(pin));
        d.frames(1);
        d.pinned_motion(pin, egui::vec2(0.0, 40.0));
        d.heights().0 - start_height
    }

    let slow = height_change(0.5);
    let fast = height_change(10.0);
    assert!(slow > 0.0 && slow < fast, "the track slider Alternate Drag Speed setting changes sensitivity: {slow} < {fast}");
}

fn track_edge_height_change(slider: &str, edge: &str, alternate: bool) -> f32 {
    let mut d = Driver::demo();
    if alternate {
        d.harness.state_mut().session.state.timeline_ui.track_control_alternate_drag_speed = "Shift + Drag".into();
    }
    let handle = rect_of(&mut d, &format!("timeline.trackSlider.{slider}.{edge}"));
    let start_height = if slider == "video" { d.heights().0 } else { d.heights().1 };
    let start = handle.center();
    let dy = if edge == "topCircle" { 80.0 } else { -80.0 };
    let mut alternate_change = None;

    if alternate {
        d.pointer_event(egui::Event::PointerMoved(start));
        d.pointer_event(egui::Event::PointerButton { pos: start, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
        d.harness.input_mut().events.push(egui::Event::ModifiersChanged(egui::Modifiers::SHIFT));
        let pin = start + egui::vec2(0.0, 8.0);
        d.harness.input_mut().events.push(egui::Event::PointerMoved(pin));
        d.frames(1);
        assert!(d.app().tl.zoombar_cursor_lock.is_some(), "the {slider} {edge} Shift drag captures the pointer");
        d.pinned_motion(pin, egui::vec2(0.0, dy));
        assert_eq!(d.harness.output().platform_output.cursor_icon, egui::CursorIcon::None, "the {slider} {edge} Alternate Drag Speed hides the cursor");
        let moved_height = if slider == "video" { d.heights().0 } else { d.heights().1 };
        alternate_change = Some((moved_height - start_height).abs());
        assert!((moved_height - start_height).abs() > 0.1, "the hidden {slider} {edge} drag changes track height");
        d.frames(1);
        let idle_height = if slider == "video" { d.heights().0 } else { d.heights().1 };
        assert!((idle_height - moved_height).abs() < 1e-4, "an idle frame cannot replay the {slider} {edge} movement");
        d.harness.input_mut().events.push(egui::Event::PointerMoved(pin));
        d.frames(1);
        let warp_height = if slider == "video" { d.heights().0 } else { d.heights().1 };
        assert!((warp_height - moved_height).abs() < 1e-4, "the native warp cannot replay the {slider} {edge} movement");
        d.pinned_motion(pin, egui::vec2(0.0, -dy));
        let returned_height = if slider == "video" { d.heights().0 } else { d.heights().1 };
        assert!(
            (returned_height - start_height).abs() < (moved_height - start_height).abs(),
            "reversing the hidden {slider} {edge} drag moves the track height back toward its start"
        );
        d.harness.input_mut().events.push(egui::Event::ModifiersChanged(egui::Modifiers::default()));
        d.harness.input_mut().events.push(egui::Event::PointerButton {
            pos: pin,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: Default::default(),
        });
        d.frames(2);
    } else {
        d.drag(&format!("timeline.trackSlider.{slider}.{edge}"), 0.5, dy);
    }

    let end_height = if slider == "video" { d.heights().0 } else { d.heights().1 };
    alternate_change.unwrap_or_else(|| (end_height - start_height).abs())
}

#[test]
fn alternate_speed_slows_each_track_slider_edge_circle() {
    for (slider, edge) in [("video", "topCircle"), ("video", "bottomCircle"), ("audio", "topCircle"), ("audio", "bottomCircle")] {
        let slow = track_edge_height_change(slider, edge, true);
        let normal = track_edge_height_change(slider, edge, false);
        assert!(slow > 0.0 && slow < normal, "the {slider} {edge} edge adjusts height more slowly with Alternate Drag Speed: {slow} < {normal}");
    }
}

#[test]
fn a_clipped_track_header_edge_keeps_its_track_height_drag() {
    let mut d = Driver::demo();
    let (video_before, audio_before) = d.heights();

    d.drag("timeline.track.V1.resize", 0.5, -12.0);

    let (video_after, audio_after) = d.heights();
    assert!(video_after > video_before + 1.0, "header edge resizes video tracks: {video_before} -> {video_after}");
    assert_eq!(audio_after, audio_before, "a video header drag leaves audio height unchanged");
}

#[test]
fn dragging_the_track_slider_from_above_the_thumb_scrolls_instead_of_resizing() {
    let mut d = Driver::demo();
    d.add_many_tracks(6);
    d.frames(8);
    let bar = rect_of(&mut d, "timeline.trackSlider.video.track");
    let thumb = rect_of(&mut d, "timeline.trackSlider.video");
    assert!(thumb.min.y - bar.min.y > 20.0, "test needs free rail above the thumb: {bar:?}, {thumb:?}");

    let height_before = d.app().ui.timeline.video_track_h;
    let scroll_before = d.app().ui.timeline.v_scroll;
    let x = bar.center().x;
    // Stay just outside the top resize zone, then move toward the video slider's increasing-scroll
    // direction. The video rail is inverted, so upward pointer motion reveals more top tracks.
    let start = egui::pos2(x, thumb.min.y - 13.0);
    let end = start - egui::vec2(0.0, 24.0);
    d.ok("ui.drag", json!({"from": {"x": start.x, "y": start.y}, "to": {"x": end.x, "y": end.y}}));
    d.frames(3);

    let view = &d.app().ui.timeline;
    assert_eq!(view.video_track_h, height_before, "a drag originating outside the thumb must not resize tracks");
    assert!((view.v_scroll - scroll_before).abs() > 1.0, "the outside-thumb drag scrolls the view: {scroll_before} -> {}", view.v_scroll);
}

#[test]
fn the_outer_top_video_header_edge_keeps_its_track_height_drag() {
    let mut d = Driver::demo();
    let (top_video, _) = d.labels();
    let (video_before, audio_before) = d.heights();

    d.drag(&format!("timeline.track.{top_video}.resizeTop"), 0.5, -12.0);

    let (video_after, audio_after) = d.heights();
    assert!(video_after > video_before + 1.0, "the outer top edge resizes video tracks: {video_before} -> {video_after}");
    assert_eq!(audio_after, audio_before, "resizing the video pane leaves audio height unchanged");
}

#[test]
fn the_outer_bottom_audio_header_edge_keeps_its_track_height_drag() {
    let mut d = Driver::demo();
    let (_, last_audio) = d.labels();
    let (video_before, audio_before) = d.heights();

    d.drag(&format!("timeline.track.{last_audio}.resize"), 0.5, 12.0);

    let (video_after, audio_after) = d.heights();
    assert!(audio_after > audio_before + 1.0, "the outer bottom edge resizes audio tracks: {audio_before} -> {audio_after}");
    assert_eq!(video_after, video_before, "resizing the audio pane leaves video height unchanged");
}

/// Every shape drawn this frame, flattened.
fn flat_shapes(d: &Driver) -> Vec<egui::Shape> {
    fn walk(s: &egui::Shape, out: &mut Vec<egui::Shape>) {
        match s {
            egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, out)),
            other => out.push(other.clone()),
        }
    }
    let mut out = Vec::new();
    d.harness.output().shapes.iter().for_each(|c| walk(&c.shape, &mut out));
    out
}

fn rect_of(d: &mut Driver, id: &str) -> egui::Rect {
    let v = d.ok("ui.elements", json!({"prefix": id}));
    let e = v.as_array().unwrap().iter().find(|e| e["id"] == json!(id)).unwrap_or_else(|| panic!("no element {id}")).clone();
    let r: Vec<f32> = e["rect"].as_array().unwrap().iter().map(|n| n.as_f64().unwrap() as f32).collect();
    egui::Rect::from_min_size(egui::pos2(r[0], r[1]), egui::vec2(r[2], r[3]))
}

fn audio_a1_a2_divider_y(d: &mut Driver) -> f32 {
    // A1 or A2 may be clipped completely once the divider is snapped to a viewport edge.
    // Reconstruct the exact row boundary in screen coordinates from the rendered timeline state.
    let layout = d.app().tl.layout.as_ref().expect("timeline layout");
    layout.split_y + 5.0 + d.app().ui.timeline.audio_track_h - d.app().ui.timeline.a_scroll + 1.0
}

fn audio_window_height(d: &Driver) -> f32 {
    let layout = d.app().tl.layout.as_ref().expect("timeline layout");
    // Match the audio-area rectangle built by the Timeline: content bottom minus the master
    // strip, less the divider and audio-area top.
    (layout.content.max.y - 34.0 - layout.split_y - 5.0).max(0.0)
}

fn track_slider_thumb_height(track_height: f32, bar_height: f32, min_height: f32) -> f32 {
    let max_height = 220.0f32.max(min_height * 2.0);
    let fraction = 1.0 - (track_height.clamp(min_height, max_height) / min_height).ln() / (max_height / min_height).ln();
    34.0 + fraction.clamp(0.0, 1.0) * (bar_height - 34.0).max(1.0)
}

#[test]
fn audio_outer_edge_snaps_without_moving_the_rendered_inner_boundary() {
    let mut probe = Driver::demo();
    probe.add_many_tracks(6);
    let audio_window = audio_window_height(&probe);
    let audio_count = probe.app().session.active_sequence().unwrap().audio_tracks.len();
    let slots = audio_count as f32 + 1.0 / 3.0;
    let last_whole_divider = (slots - 1.0 / 3.0).round();

    // Independently drive the outer edge to both neighboring endpoints, starting with A1/A2
    // exactly at the inner viewport edge. The test measures the rendered row boundary itself,
    // not the slider circles or just the internal scroll ratio.
    for detent in [last_whole_divider, slots] {
        let mut d = Driver::demo();
        d.add_many_tracks(6);
        let bar = rect_of(&mut d, "timeline.trackSlider.audio.track");
        let target_height = (audio_window + 0.5) / (detent - 1.0);
        let start_height = target_height + 6.0;
        {
            let app = d.harness.state_mut();
            app.session.state.timeline_ui.track_slider_decouple = true;
            app.session.state.timeline_ui.track_slider_snap = true;
            app.session.state.timeline_ui.track_slider_smooth = false;
            app.ui.timeline.audio_track_h = start_height;
            app.ui.timeline.a_scroll = start_height - 0.5;
        }
        d.frames(4);

        let divider_before = audio_a1_a2_divider_y(&mut d);
        let a2_controls_before = [
            rect_of(&mut d, "timeline.track.A2.locked").center().y,
            rect_of(&mut d, "timeline.track.A2.keyframes").center().y,
            rect_of(&mut d, "timeline.track.A2.syncLock").center().y,
            rect_of(&mut d, "timeline.track.A2.muted").center().y,
            rect_of(&mut d, "timeline.track.A2.solo").center().y,
            rect_of(&mut d, "timeline.track.A2.voiceover").center().y,
        ];
        assert!(divider_before.is_finite(), "the rendered A1/A2 boundary is visible before the snap");
        let thumb_before = rect_of(&mut d, "timeline.trackSlider.audio");
        let target_thumb_height = track_slider_thumb_height(target_height, bar.height(), audio_window / slots);
        let outward_drag = target_thumb_height - thumb_before.height();
        let available_thumb = bar.max.y + 2.0 - thumb_before.min.y;
        assert!(
            target_thumb_height <= available_thumb + 0.1,
            "detent thumb fits with the inner edge fixed: target {target_thumb_height}, available {available_thumb}"
        );
        assert!(outward_drag > 2.0, "the endpoint requires an actual outer-edge drag: {outward_drag}");
        // Slightly pass the detent so the fractional end slot is tested after the snap
        // threshold, rather than exactly at the tie with the preceding whole-track detent.
        d.drag("timeline.trackSlider.audio.bottomCircle", 0.5, outward_drag + 2.0);

        let divider_after = audio_a1_a2_divider_y(&mut d);
        assert!((divider_after - divider_before).abs() < 0.01, "the rendered A1/A2 boundary must not move: {divider_before} -> {divider_after}");
        let a2_controls_after = [
            rect_of(&mut d, "timeline.track.A2.locked").center().y,
            rect_of(&mut d, "timeline.track.A2.keyframes").center().y,
            rect_of(&mut d, "timeline.track.A2.syncLock").center().y,
            rect_of(&mut d, "timeline.track.A2.muted").center().y,
            rect_of(&mut d, "timeline.track.A2.solo").center().y,
            rect_of(&mut d, "timeline.track.A2.voiceover").center().y,
        ];
        for (before, after) in a2_controls_before.into_iter().zip(a2_controls_after) {
            assert_eq!(after, before, "A2 header control must not move during an outer-edge snap");
        }
        let view = &d.app().ui.timeline;
        let snapped_edge = (audio_window + view.a_scroll + 2.0) / view.audio_track_h;
        assert!(
            (snapped_edge - detent).abs() < 0.05,
            "outer edge reaches detent {detent} without an in-between position: {snapped_edge}; target height {target_height}, actual height {}, scroll {}, target thumb {target_thumb_height}, available thumb {available_thumb}",
            view.audio_track_h,
            view.a_scroll
        );
        let outer_line_offset = audio_window + view.a_scroll - detent * view.audio_track_h;
        assert!((outer_line_offset + 1.0).abs() < 0.1, "audio outer white line clears the physical timeline edge by one point: {outer_line_offset}");
    }
}

#[test]
fn repeated_audio_outer_snaps_keep_a1_a2_and_its_header_controls_pinned_with_many_tracks() {
    let mut d = Driver::demo();
    d.add_many_tracks(6);
    let bar = rect_of(&mut d, "timeline.trackSlider.audio.track");
    let window = audio_window_height(&d);
    let slots = d.app().session.active_sequence().unwrap().audio_tracks.len() as f32 + 1.0 / 3.0;
    {
        let app = d.harness.state_mut();
        app.session.state.timeline_ui.track_slider_decouple = true;
        app.session.state.timeline_ui.track_slider_snap = true;
        app.session.state.timeline_ui.track_slider_smooth = false;
        // Start with the visible A1/A2 boundary pinned to the viewport's inner edge.
        app.ui.timeline.audio_track_h = (window + 0.5) / 3.0 + 8.0;
        app.ui.timeline.a_scroll = app.ui.timeline.audio_track_h - 0.5;
    }
    d.frames(4);

    let mut fixed_boundary = audio_a1_a2_divider_y(&mut d);
    let mut fixed_controls =
        ["locked", "keyframes", "syncLock", "muted", "solo", "voiceover"].map(|name| rect_of(&mut d, &format!("timeline.track.A2.{name}")).center().y);

    // Reproduce A3/A4, then A2/A3. Regrab the outer handle between snaps, as in the report.
    for detent in [4.0, 3.0] {
        let current = rect_of(&mut d, "timeline.trackSlider.audio");
        let target_height = (window + 0.5) / (detent - 1.0);
        let target_thumb = track_slider_thumb_height(target_height, bar.height(), window / slots);
        let delta = target_thumb - current.height();
        d.drag("timeline.trackSlider.audio.bottomCircle", 0.5, delta + delta.signum() * 2.0);

        let boundary = audio_a1_a2_divider_y(&mut d);
        assert!((boundary - fixed_boundary).abs() < 0.01, "A1/A2 visible boundary moved at detent {detent}: {fixed_boundary} -> {boundary}");
        let controls =
            ["locked", "keyframes", "syncLock", "muted", "solo", "voiceover"].map(|name| rect_of(&mut d, &format!("timeline.track.A2.{name}")).center().y);
        for (before, after) in fixed_controls.into_iter().zip(controls) {
            assert!((after - before).abs() < 0.01, "A2 control moved by a visible pixel during outer-edge snap to {detent}: {before} -> {after}");
        }
        let view = &d.app().ui.timeline;
        let actual_detent = (window + view.a_scroll + 1.0) / view.audio_track_h;
        assert!((actual_detent - detent).abs() < 0.02, "outer edge reaches detent {detent}: {actual_detent}");
        fixed_boundary = boundary;
        fixed_controls = controls;
    }

    // Now move the inner edge to a different row after both outer detents. The A3/A4 line is
    // the physical separator at the opposite edge of the edit area and must stay at that same
    // screen position. Read it from the rendered timeline row layout, not slider values.
    let outer_separator_y = d
        .app()
        .tl
        .layout
        .as_ref()
        .expect("timeline layout before the final inner snap")
        .rows
        .iter()
        .find(|row| row.kind == filmcraft_project::TrackKind::Audio && row.index == 3)
        .expect("A3/A4 physical separator")
        .rect
        .min
        .y;
    let current = rect_of(&mut d, "timeline.trackSlider.audio");
    let target_height = window + 1.0;
    let target_thumb = track_slider_thumb_height(target_height, bar.height(), window / slots);
    d.drag("timeline.trackSlider.audio.topCircle", 0.5, current.height() - target_thumb + 2.0);
    let row = d
        .app()
        .tl
        .layout
        .as_ref()
        .expect("timeline layout after the final inner snap")
        .rows
        .iter()
        .find(|row| row.kind == filmcraft_project::TrackKind::Audio && row.index == 3)
        .expect("A3/A4 physical separator after snap");
    let separator_after = row.rect.min.y;
    assert!(
        (separator_after - outer_separator_y).abs() < 0.01,
        "the final inner snap moved the opposite physical A3/A4 timeline divider: {outer_separator_y} -> {separator_after}"
    );
}

#[test]
fn actual_inner_then_outer_audio_snaps_keep_rendered_boundary_fixed() {
    let mut d = Driver::demo();
    d.add_many_tracks(8);
    let bar = rect_of(&mut d, "timeline.trackSlider.audio.track");
    let window = audio_window_height(&d);
    let slots = d.app().session.active_sequence().unwrap().audio_tracks.len() as f32 + 1.0 / 3.0;
    {
        let app = d.harness.state_mut();
        app.session.state.timeline_ui.track_slider_decouple = true;
        app.session.state.timeline_ui.track_slider_snap = true;
        app.session.state.timeline_ui.track_slider_smooth = false;
        // Begin away from either scroll endpoint so the inner-edge snap has a stable viewport
        // anchor and can snap to the A1/A2 separator through the real handle interaction.
        app.ui.timeline.audio_track_h = 120.0;
        app.ui.timeline.a_scroll = 2.5 * 120.0 - window;
    }
    d.frames(4);

    // The inner handle is about to snap while A3's physical row stays pinned at the opposite
    // viewport edge. Measure the rendered source-patch control in the timeline edit area.
    let outer_row_y_before = rect_of(&mut d, "timeline.track.A3.sourcePatch").center().y;
    let inner_anchor = (d.app().ui.timeline.a_scroll + window) / d.app().ui.timeline.audio_track_h;
    let first_height = (window + 1.0) / (inner_anchor - 1.0);
    let thumb = rect_of(&mut d, "timeline.trackSlider.audio");
    let first_len = track_slider_thumb_height(first_height, bar.height(), window / slots);
    d.drag("timeline.trackSlider.audio.topCircle", 0.5, thumb.height() - first_len + 2.0);
    let (inner_scroll, inner_height) = (d.app().ui.timeline.a_scroll, d.app().ui.timeline.audio_track_h);
    let inner_detent = (inner_scroll - 1.0) / inner_height;
    assert!((inner_detent - 1.0).abs() < 0.02, "inner handle really snaps to A1/A2: {inner_detent}");
    let outer_row_y_after = rect_of(&mut d, "timeline.track.A3.sourcePatch").center().y;
    assert!(
        (outer_row_y_after - outer_row_y_before).abs() < 0.01,
        "inner-edge snap moved the opposite physical timeline row in the edit area: {outer_row_y_before} -> {outer_row_y_after}"
    );

    let mut fixed_boundary = audio_a1_a2_divider_y(&mut d);
    let mut fixed_controls =
        ["locked", "keyframes", "syncLock", "muted", "solo", "voiceover"].map(|name| rect_of(&mut d, &format!("timeline.track.A2.{name}")).center().y);
    for detent in [4.0, 3.0] {
        let view = &d.app().ui.timeline;
        let anchor = (view.a_scroll + 0.5) / view.audio_track_h;
        let target_height = (window + 0.5) / (detent - anchor);
        let thumb = rect_of(&mut d, "timeline.trackSlider.audio");
        let target_len = track_slider_thumb_height(target_height, bar.height(), window / slots);
        d.drag("timeline.trackSlider.audio.bottomCircle", 0.5, target_len - thumb.height() + 2.0);

        let boundary = audio_a1_a2_divider_y(&mut d);
        assert!((boundary - fixed_boundary).abs() < 0.01, "rendered A1/A2 boundary moved at detent {detent}: {fixed_boundary} -> {boundary}");
        let controls =
            ["locked", "keyframes", "syncLock", "muted", "solo", "voiceover"].map(|name| rect_of(&mut d, &format!("timeline.track.A2.{name}")).center().y);
        for (before, after) in fixed_controls.into_iter().zip(controls) {
            assert!((after - before).abs() < 0.01, "A2 control moved by a visible pixel at outer detent {detent}: {before} -> {after}");
        }
        let view = &d.app().ui.timeline;
        let outer_detent = (window + view.a_scroll + 1.0) / view.audio_track_h;
        assert!((outer_detent - detent).abs() < 0.02, "outer edge reaches A3/A4 then A2/A3 detent {detent}: {outer_detent}");
        fixed_boundary = boundary;
        fixed_controls = controls;
    }
}

#[test]
fn audio_outer_edge_snap_keeps_inner_view_fixed_and_middle_drag_moves_visually() {
    let mut d = Driver::demo();
    d.add_many_tracks(6);
    {
        let app = d.harness.state_mut();
        app.session.state.timeline_ui.track_slider_decouple = true;
        app.session.state.timeline_ui.track_slider_snap = true;
        app.session.state.timeline_ui.track_slider_smooth = false;
        // Start away from the top so the fixed inner edge has a meaningful content position.
        app.ui.timeline.audio_track_h = 600.0;
        // Put the A1/A2 row boundary exactly at the visible inner edge, as if snapped there.
        app.ui.timeline.a_scroll = 601.0;
    }
    d.frames(4);

    // Resize from the other end while the A1/A2 visible boundary is the captured anchor.
    let height_before = d.app().ui.timeline.audio_track_h;
    let inner_edge_before = audio_a1_a2_divider_y(&mut d);
    d.drag("timeline.trackSlider.audio.bottomCircle", 0.5, 20.0);
    let height_after = d.app().ui.timeline.audio_track_h;
    assert!((height_after - height_before).abs() > 1.0, "outer-edge drag resizes audio tracks");
    let inner_edge_after = audio_a1_a2_divider_y(&mut d);
    assert!((inner_edge_after - inner_edge_before).abs() < 0.01, "outer-edge resize keeps the rendered inner timeline boundary fixed");

    // Re-grabbing and moving the outer edge to another detent must not accumulate a pixel nudge.
    d.drag("timeline.trackSlider.audio.bottomCircle", 0.5, -12.0);
    let boundary_again = audio_a1_a2_divider_y(&mut d);
    assert!((boundary_again - inner_edge_after).abs() < 0.01, "a later outer-edge snap still keeps the rendered inner boundary fixed");

    let thumb_before = rect_of(&mut d, "timeline.trackSlider.audio");
    let scroll_before_middle = d.app().ui.timeline.a_scroll;
    d.drag("timeline.trackSlider.audio", 0.5, 30.0);
    let thumb_after = rect_of(&mut d, "timeline.trackSlider.audio");
    let scroll_after_middle = d.app().ui.timeline.a_scroll;
    assert!((scroll_after_middle - scroll_before_middle).abs() > 1.0, "middle drag changes the audio scroll");
    assert!((thumb_after.min.y - thumb_before.min.y).abs() > 1.0, "middle drag moves the slider visually");

    // The repeated inner/outer snaps must leave a usable slider that can still reveal the
    // one-third empty slot below the last audio track.
    d.drag("timeline.trackSlider.audio.topCircle", 0.5, 15.0);
    let bar = rect_of(&mut d, "timeline.trackSlider.audio.track");
    let thumb = rect_of(&mut d, "timeline.trackSlider.audio");
    let travel_to_end = (bar.max.y - thumb.max.y).max(0.0);
    d.drag("timeline.trackSlider.audio", 0.5, travel_to_end + 2.0);
    let view = &d.app().ui.timeline;
    let audio_count = d.app().session.active_sequence().unwrap().audio_tracks.len();
    let slots = audio_count as f32 + 1.0 / 3.0;
    let max_scroll = (slots * view.audio_track_h - audio_window_height(&d)).max(0.0);
    assert!(
        (view.a_scroll - max_scroll).abs() < 2.0,
        "slider reaches the one-third slot below the last audio track: scroll {}, expected {max_scroll}, height {}, slots {slots}, animation {:?}",
        view.a_scroll,
        view.audio_track_h,
        d.app().tl.track_anim
    );
}

#[test]
fn many_video_tracks_reach_the_top_reveal_after_repeated_edge_resizes() {
    let mut d = Driver::demo();
    d.add_many_tracks(6);
    {
        let app = d.harness.state_mut();
        app.session.state.timeline_ui.track_slider_decouple = true;
        app.session.state.timeline_ui.track_slider_snap = true;
        app.session.state.timeline_ui.track_slider_smooth = false;
        app.ui.timeline.video_track_h = 600.0;
        app.ui.timeline.v_scroll = 300.0;
    }
    d.frames(4);

    // Exercise both video ends and regrab the outer edge before scrolling to the reveal slot.
    d.drag("timeline.trackSlider.video.topCircle", 0.5, -18.0);
    d.drag("timeline.trackSlider.video.bottomCircle", 0.5, 14.0);
    d.drag("timeline.trackSlider.video.topCircle", 0.5, -10.0);
    let bar = rect_of(&mut d, "timeline.trackSlider.video.track");
    let thumb = rect_of(&mut d, "timeline.trackSlider.video");
    let travel_to_top = (thumb.min.y - bar.min.y).max(0.0);
    d.drag("timeline.trackSlider.video", 0.5, -travel_to_top - 2.0);

    let view = &d.app().ui.timeline;
    let layout = d.app().tl.layout.as_ref().expect("timeline layout");
    let window = layout.split_y - layout.content.min.y;
    let slots = d.app().session.active_sequence().unwrap().video_tracks.len() as f32 + 1.0 / 3.0;
    let max_scroll = (slots * view.video_track_h - window).max(0.0);
    assert!(
        (view.v_scroll - max_scroll).abs() < 2.0,
        "video slider reaches the one-third reveal above the top track: scroll {}, expected {max_scroll}, height {}, slots {slots}",
        view.v_scroll,
        view.video_track_h
    );
}

#[test]
fn middle_drag_never_snaps_video_or_audio_track_views() {
    for (id, kind) in [("timeline.trackSlider.video", "video"), ("timeline.trackSlider.audio", "audio")] {
        let mut d = Driver::demo();
        d.add_many_tracks(6);
        let window = if kind == "video" {
            let layout = d.app().tl.layout.as_ref().expect("timeline layout");
            layout.split_y - layout.content.min.y
        } else {
            audio_window_height(&d)
        };
        let sequence = d.app().session.active_sequence().unwrap();
        let count = if kind == "video" { sequence.video_tracks.len() } else { sequence.audio_tracks.len() };
        let slots = count as f32 + 1.0 / 3.0;
        {
            let app = d.harness.state_mut();
            app.session.state.timeline_ui.track_slider_decouple = true;
            app.session.state.timeline_ui.track_slider_snap = true;
            app.session.state.timeline_ui.track_slider_smooth = false;
            if kind == "video" {
                app.ui.timeline.video_track_h = 100.0;
                app.ui.timeline.v_scroll = 137.3;
            } else {
                app.ui.timeline.audio_track_h = 100.0;
                app.ui.timeline.a_scroll = 137.3;
            }
        }
        d.frames(4);
        let before = if kind == "video" { d.app().ui.timeline.v_scroll } else { d.app().ui.timeline.a_scroll };
        d.drag(id, 0.5, 13.7);
        let view = &d.app().ui.timeline;
        let (scroll, height) = if kind == "video" { (view.v_scroll, view.video_track_h) } else { (view.a_scroll, view.audio_track_h) };
        let live_max = (slots * height - window).max(0.0);
        let coordinate = (if kind == "video" { live_max - scroll } else { scroll }) / height;
        assert!((scroll - before).abs() > 1.0, "the {kind} middle drag moves the view");
        assert!((coordinate - coordinate.round()).abs() > 0.05, "the {kind} middle drag remains between white-line detents: {coordinate}");
    }
}

#[test]
fn video_inner_edge_keeps_a_midrow_anchor_and_can_resize_across_detents() {
    let mut d = Driver::demo();
    d.add_many_tracks(8);
    let layout = d.app().tl.layout.as_ref().expect("timeline layout");
    let window = layout.split_y - layout.content.min.y;
    let slots = d.app().session.active_sequence().unwrap().video_tracks.len() as f32 + 1.0 / 3.0;
    {
        let app = d.harness.state_mut();
        app.session.state.timeline_ui.track_slider_decouple = true;
        app.session.state.timeline_ui.track_slider_snap = true;
        app.session.state.timeline_ui.track_slider_smooth = false;
        app.ui.timeline.video_track_h = 100.0;
        // Pin the opposite visible edge half a point below the Vn divider so this real outer
        // edge drag reaches the final one-third reveal detent.
        app.ui.timeline.v_scroll = 99.5;
        // The captured opposite visible edge lies halfway through a track. It must remain at
        // that exact screen position without rounding to a nearby divider and limiting resize.
        app.ui.timeline.v_scroll = 5.5 * 100.0 - window;
    }
    d.frames(4);

    let before = &d.app().ui.timeline;
    let fixed_edge = (before.v_scroll + window) / before.video_track_h;
    let initial_height = before.video_track_h;
    d.drag("timeline.trackSlider.video.bottomCircle", 0.5, 35.0);
    let after = &d.app().ui.timeline;
    let fixed_after = (after.v_scroll + window) / after.video_track_h;
    assert!(after.video_track_h < initial_height - 5.0, "the inner video edge continues resizing past nearby dividers");
    assert!((fixed_after - fixed_edge).abs() < 0.02, "the opposite mid-row visible boundary stays pinned");

    let moved_edge = (after.v_scroll - 1.0) / after.video_track_h;
    assert!((moved_edge - moved_edge.round()).abs() < 0.05, "the moved edge settles on a white-line detent: {moved_edge}");
    assert!(after.v_scroll <= (slots * after.video_track_h - window).max(0.0) + 0.01);
}

#[test]
fn video_and_audio_inner_snaps_keep_the_opposite_physical_track_row_pinned() {
    for (kind, handle, track_kind) in [
        ("video", "timeline.trackSlider.video.bottomCircle", filmcraft_project::TrackKind::Video),
        ("audio", "timeline.trackSlider.audio.topCircle", filmcraft_project::TrackKind::Audio),
    ] {
        let mut d = Driver::demo();
        // Exactly four rows on each side, matching the physical track count used by the
        // divider visibility regression. A taller row height puts the opposite row in view.
        d.add_many_tracks(1);
        let window = if kind == "video" {
            let layout = d.app().tl.layout.as_ref().expect("timeline layout");
            layout.split_y - layout.content.min.y
        } else {
            audio_window_height(&d)
        };
        {
            let app = d.harness.state_mut();
            app.session.state.timeline_ui.track_slider_decouple = true;
            app.session.state.timeline_ui.track_slider_snap = true;
            app.session.state.timeline_ui.track_slider_smooth = false;
            if kind == "video" {
                app.ui.timeline.video_track_h = 600.0;
                app.ui.timeline.v_scroll = 3.5 * 600.0 - window;
            } else {
                app.ui.timeline.audio_track_h = 600.0;
                app.ui.timeline.a_scroll = 3.5 * 600.0 - window;
            }
        }
        d.frames(4);

        // Measure the physical track control drawn in the edit area. The opposite viewport
        // edge passes through this row's center and must stay pinned while the inner edge snaps.
        let row_y_before = d
            .app()
            .tl
            .layout
            .as_ref()
            .expect("timeline layout")
            .rows
            .iter()
            .find(|row| row.kind == track_kind && row.index == 3)
            .expect("the anchored physical row")
            .rect
            .center()
            .y;
        let initial_height = if kind == "video" { d.app().ui.timeline.video_track_h } else { d.app().ui.timeline.audio_track_h };
        let initial_scroll = if kind == "video" { d.app().ui.timeline.v_scroll } else { d.app().ui.timeline.a_scroll };
        let initial_detent = (initial_scroll - 1.0) / initial_height;
        let height_before = if kind == "video" { d.app().ui.timeline.video_track_h } else { d.app().ui.timeline.audio_track_h };
        let anchor = 3.5;
        let target_detent = 2.0;
        let target_height = (window + 1.0) / (anchor - target_detent);
        let bar = rect_of(&mut d, &format!("timeline.trackSlider.{kind}.track"));
        let thumb = rect_of(&mut d, &format!("timeline.trackSlider.{kind}"));
        let target_thumb = track_slider_thumb_height(target_height, bar.height(), window / (4.0 + 1.0 / 3.0));
        let drag_distance = if kind == "video" { target_thumb - thumb.height() + 2.0 } else { thumb.height() - target_thumb + 2.0 };
        d.drag(handle, 0.5, drag_distance);
        let (scroll_after, height_after) = if kind == "video" {
            (d.app().ui.timeline.v_scroll, d.app().ui.timeline.video_track_h)
        } else {
            (d.app().ui.timeline.a_scroll, d.app().ui.timeline.audio_track_h)
        };
        let snapped_edge = (scroll_after - 1.0) / height_after;
        let row_y_after = d
            .app()
            .tl
            .layout
            .as_ref()
            .expect("timeline layout after snap")
            .rows
            .iter()
            .find(|row| row.kind == track_kind && row.index == 3)
            .expect("the anchored physical row after snap")
            .rect
            .center()
            .y;
        assert!((height_after - height_before).abs() > 1.0, "the {kind} inner edge actually resizes its tracks: {height_before} -> {height_after}");
        assert!((snapped_edge - initial_detent).abs() > 0.1, "the {kind} inner edge snaps to a different row boundary: {initial_detent} -> {snapped_edge}");
        assert!((snapped_edge - target_detent).abs() < 0.02, "the {kind} inner edge reaches requested detent {target_detent}: {snapped_edge}");
        assert!((snapped_edge - snapped_edge.round()).abs() < 0.02, "the moved physical {kind} timeline edge actually snaps to a row boundary: {snapped_edge}");
        assert!(
            (row_y_after - row_y_before).abs() < 0.01,
            "the opposite physical {kind} track row moved in the timeline edit area: {row_y_before} -> {row_y_after}"
        );
    }
}

#[test]
fn audio_outer_edge_keeps_the_visible_a4_separator_pinned_through_the_live_snap() {
    let mut d = Driver::open(demo_session(), builder().with_size(egui::vec2(1600.0, 1400.0)));
    d.add_many_tracks(1);
    let window = audio_window_height(&d);
    let count = d.app().session.active_sequence().unwrap().audio_tracks.len();
    assert_eq!(count, 4, "the physical timeline check uses four audio tracks");
    {
        let app = d.harness.state_mut();
        app.session.state.timeline_ui.track_slider_decouple = true;
        app.session.state.timeline_ui.track_slider_snap = true;
        app.session.state.timeline_ui.track_slider_smooth = false;
        app.ui.timeline.audio_track_h = 600.0;
        // The visible A3/A4 separator is 1.5 points from the captured audio viewport edge.
        app.ui.timeline.a_scroll = 3.0 * 600.0 - 1.5;
    }
    d.frames(4);

    let boundary_y = |d: &Driver| {
        d.app()
            .tl
            .layout
            .as_ref()
            .expect("timeline layout")
            .rows
            .iter()
            .find(|row| row.kind == filmcraft_project::TrackKind::Audio && row.index == 3)
            .expect("the visible A3/A4 physical separator")
            .rect
            .min
            .y
            - 0.5 // timeline.rs paints the audio separator on the preceding row's lower edge
    };
    let before = boundary_y(&d);
    let pane_top = d.app().tl.layout.as_ref().unwrap().split_y + 5.0;
    assert!((before - pane_top - 1.0).abs() < 0.01, "the painted A3/A4 separator is visible one point inside the audio pane");

    let bar = rect_of(&mut d, "timeline.trackSlider.audio.track");
    let thumb = rect_of(&mut d, "timeline.trackSlider.audio");
    let target_detent = 4.0;
    let target_height = window + 0.5;
    let target_thumb = track_slider_thumb_height(target_height, bar.height(), window / (count as f32 + 1.0 / 3.0));
    let circle = rect_of(&mut d, "timeline.trackSlider.audio.bottomCircle");
    let start = circle.center();
    let drag_distance = target_thumb - thumb.height() + 2.0;
    d.pointer_event(egui::Event::PointerMoved(start));
    d.pointer_event(egui::Event::PointerButton { pos: start, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
    let mut maximum_boundary_drift = 0.0_f32;
    for step in 1..=12 {
        let y = start.y + drag_distance * step as f32 / 12.0;
        d.pointer_event(egui::Event::PointerMoved(egui::pos2(start.x, y)));
        maximum_boundary_drift = maximum_boundary_drift.max((boundary_y(&d) - before).abs());
    }

    let view = &d.app().ui.timeline;
    let actual_detent = (window + view.a_scroll + 2.0) / view.audio_track_h;
    assert!(view.audio_track_h < 599.0, "the audio outer edge reaches a new track-size detent");
    assert!((actual_detent - target_detent).abs() < 0.02, "the audio side actually reaches detent {target_detent}: {actual_detent}");
    let after = boundary_y(&d);
    assert!(
        maximum_boundary_drift < 1.0,
        "dragging the opposite audio edge visibly moved the physical A3/A4 separator: {before} -> max drift {maximum_boundary_drift}"
    );
    assert!((after - before).abs() < 1.0, "snapping the opposite audio edge visibly moved the physical A3/A4 separator: {before} -> {after}");
    d.pointer_event(egui::Event::PointerButton {
        pos: egui::pos2(start.x, start.y + drag_distance),
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: egui::Modifiers::NONE,
    });
    assert!((boundary_y(&d) - before).abs() < 1.0, "releasing the audio edge drag visibly moved the physical A3/A4 separator");
}

#[test]
fn video_outer_edge_keeps_the_mirrored_v1_separator_pinned_through_the_live_snap() {
    let mut d = Driver::open(demo_session(), builder().with_size(egui::vec2(1600.0, 1400.0)));
    d.add_many_tracks(1);
    let layout = d.app().tl.layout.as_ref().expect("timeline layout");
    let split_y = layout.split_y;
    let window = split_y - layout.content.min.y;
    let count = d.app().session.active_sequence().unwrap().video_tracks.len();
    assert_eq!(count, 4, "the physical timeline check uses four video tracks");
    {
        let app = d.harness.state_mut();
        app.session.state.timeline_ui.track_slider_decouple = true;
        app.session.state.timeline_ui.track_slider_snap = true;
        app.session.state.timeline_ui.track_slider_smooth = false;
        app.ui.timeline.video_track_h = 600.0;
        // Video rows stack in the opposite direction; V1's lower separator mirrors A4's upper.
        app.ui.timeline.v_scroll = 0.0;
    }
    d.frames(4);

    let boundary_y = |d: &Driver| {
        d.app()
            .tl
            .layout
            .as_ref()
            .expect("timeline layout")
            .rows
            .iter()
            .find(|row| row.kind == filmcraft_project::TrackKind::Video && row.index == 0)
            .expect("the visible V1 physical separator")
            .rect
            .max
            .y
            - 0.5 // timeline.rs paints the video separator on the row's lower edge
    };
    let before = boundary_y(&d);
    assert!((before - (split_y - 0.5)).abs() < 0.01, "the painted V1 separator is visible at the video pane's lower edge");

    let bar = rect_of(&mut d, "timeline.trackSlider.video.track");
    let thumb = rect_of(&mut d, "timeline.trackSlider.video");
    let target_detent = 2.0;
    let target_height = (window + 1.0) / target_detent;
    let target_thumb = track_slider_thumb_height(target_height, bar.height(), window / (count as f32 + 1.0 / 3.0));
    let circle = rect_of(&mut d, "timeline.trackSlider.video.topCircle");
    let start = circle.center();
    let drag_distance = thumb.height() - target_thumb - 2.0;
    d.pointer_event(egui::Event::PointerMoved(start));
    d.pointer_event(egui::Event::PointerButton { pos: start, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
    let mut maximum_boundary_drift = 0.0_f32;
    for step in 1..=12 {
        let y = start.y + drag_distance * step as f32 / 12.0;
        d.pointer_event(egui::Event::PointerMoved(egui::pos2(start.x, y)));
        maximum_boundary_drift = maximum_boundary_drift.max((boundary_y(&d) - before).abs());
    }

    let view = &d.app().ui.timeline;
    let actual_detent = (window + view.v_scroll + 1.0) / view.video_track_h;
    assert!(view.video_track_h < 599.0, "the mirrored video outer edge reaches a new track-size detent");
    assert!((actual_detent - target_detent).abs() < 0.02, "the video side actually reaches detent {target_detent}: {actual_detent}");
    let after = boundary_y(&d);
    assert!(
        maximum_boundary_drift < 0.01,
        "dragging the opposite video edge visibly moved the physical V1 separator: {before} -> max drift {maximum_boundary_drift}"
    );
    assert!((after - before).abs() < 0.01, "snapping the opposite video edge moved the physical V1 separator: {before} -> {after}");
    d.pointer_event(egui::Event::PointerButton {
        pos: egui::pos2(start.x, start.y + drag_distance),
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: egui::Modifiers::NONE,
    });
    assert!((boundary_y(&d) - before).abs() < 0.01, "releasing the video edge drag moved the physical V1 separator");
}

#[test]
fn audio_inner_edge_keeps_the_opposite_physical_row_at_the_same_screen_position_across_detents() {
    for (anchor, detent) in [(2.5_f32, 1.0_f32), (3.5, 1.0), (4.5, 2.0), (5.5, 3.0)] {
        let mut d = Driver::demo();
        d.add_many_tracks(8);
        let window = audio_window_height(&d);
        let row_index = (anchor - 0.5) as usize;
        {
            let app = d.harness.state_mut();
            app.session.state.timeline_ui.track_slider_decouple = true;
            app.session.state.timeline_ui.track_slider_snap = true;
            app.session.state.timeline_ui.track_slider_smooth = false;
            app.ui.timeline.audio_track_h = 600.0;
            app.ui.timeline.a_scroll = anchor * 600.0 - window;
        }
        d.frames(4);
        let row_y = |d: &Driver| {
            d.app()
                .tl
                .layout
                .as_ref()
                .expect("timeline layout")
                .rows
                .iter()
                .find(|row| row.kind == filmcraft_project::TrackKind::Audio && row.index == row_index)
                .expect("the physical row at the fixed outer edge")
                .rect
                .center()
                .y
        };
        let before = row_y(&d);
        let bar = rect_of(&mut d, "timeline.trackSlider.audio.track");
        let thumb = rect_of(&mut d, "timeline.trackSlider.audio");
        let target_height = (window + 1.0) / (anchor - detent);
        let target_thumb = track_slider_thumb_height(target_height, bar.height(), window / 9.333_333);
        d.drag("timeline.trackSlider.audio.topCircle", 0.5, thumb.height() - target_thumb + 2.0);
        let (height, scroll) = (d.app().ui.timeline.audio_track_h, d.app().ui.timeline.a_scroll);
        let actual_detent = (scroll - 1.0) / height;
        assert!((actual_detent - detent).abs() < 0.02, "the audio inner edge reaches detent {detent} from opposite row anchor {anchor}: {actual_detent}");
        let after = row_y(&d);
        assert!((after - before).abs() < 0.01, "audio snap moved the opposite physical row at anchor {anchor}, detent {detent}: {before} -> {after}");
    }
}

#[test]
fn video_outer_edge_drag_updates_the_visible_range_before_release() {
    let mut d = Driver::demo();
    d.add_many_tracks(8);
    {
        let app = d.harness.state_mut();
        app.session.state.timeline_ui.track_slider_decouple = true;
        app.session.state.timeline_ui.track_slider_snap = false;
        app.session.state.timeline_ui.track_slider_smooth = false;
        app.ui.timeline.video_track_h = 100.0;
    }
    let layout = d.app().tl.layout.as_ref().expect("timeline layout");
    let window = layout.split_y - layout.content.min.y;
    // Keep the inner visible edge in the middle of V2, away from a white-line detent.
    d.harness.state_mut().ui.timeline.v_scroll = 2.5 * 100.0;
    d.frames(4);

    let bar = rect_of(&mut d, "timeline.trackSlider.video.track");
    let thumb_before = rect_of(&mut d, "timeline.trackSlider.video");
    let start = egui::pos2(thumb_before.center().x, thumb_before.min.y + thumb_before.width() * 0.5);
    let target_y = bar.min.y + 1.0;
    let initial_height = d.app().ui.timeline.video_track_h;
    let fixed_inner = d.app().ui.timeline.v_scroll / initial_height;
    let initial_outer = (d.app().ui.timeline.v_scroll + window) / initial_height;

    // Press then move over several frames while primary remains down. A release would hide the
    // bug: the stale active-drag geometry is reconciled only after the interaction ends.
    d.pointer_event(egui::Event::PointerMoved(start));
    d.pointer_event(egui::Event::PointerButton { pos: start, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
    for step in 1..=12 {
        let y = start.y + (target_y - start.y) * step as f32 / 12.0;
        d.pointer_event(egui::Event::PointerMoved(egui::pos2(start.x, y)));
    }

    let thumb_held = rect_of(&mut d, "timeline.trackSlider.video");
    let live = &d.app().ui.timeline;
    let live_inner = live.v_scroll / live.video_track_h;
    let live_outer = (live.v_scroll + window) / live.video_track_h;
    assert!(live.video_track_h < initial_height - 1.0, "outer edge resizes while held: {} -> {}", initial_height, live.video_track_h);
    assert!((live_inner - fixed_inner).abs() < 0.01, "the other visible boundary stays pinned while held: {fixed_inner} -> {live_inner}");
    assert!(live_outer > initial_outer + 0.05, "visible outer boundary moves toward the top while held: {initial_outer} -> {live_outer}");
    assert!(thumb_held.min.y <= start.y - 1.0, "rendered thumb follows the held outer-edge pointer in real time: {:?}, pointer y={}", thumb_held, target_y);

    d.pointer_event(egui::Event::PointerButton {
        pos: egui::pos2(start.x, target_y),
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: egui::Modifiers::NONE,
    });
    let thumb_released = rect_of(&mut d, "timeline.trackSlider.video");
    assert!(
        (thumb_released.min.y - thumb_held.min.y).abs() < 0.01 && (thumb_released.max.y - thumb_held.max.y).abs() < 0.01,
        "releasing the drag must not reconcile the visible thumb to a different position: {thumb_held:?} -> {thumb_released:?}"
    );
}

#[test]
fn video_empty_slot_snap_hides_its_divider_from_the_timeline_edit_area() {
    let mut d = Driver::open(demo_session(), builder().with_size(egui::vec2(1600.0, 1400.0)).with_pixels_per_point(1.0).wgpu());
    d.add_many_tracks(6);
    {
        let app = d.harness.state_mut();
        app.session.state.timeline_ui.track_slider_decouple = true;
        app.session.state.timeline_ui.track_slider_snap = true;
        app.session.state.timeline_ui.track_slider_smooth = false;
        app.ui.timeline.video_track_h = 100.0;
    }
    d.frames(4);
    let layout = d.app().tl.layout.as_ref().expect("timeline layout");
    let window = layout.split_y - layout.content.min.y;
    let track_count = d.app().session.active_sequence().unwrap().video_tracks.len() as f32;
    let slots = track_count + 1.0 / 3.0;
    let target_height = (window + 1.5) / (slots - 1.0);
    let bar = rect_of(&mut d, "timeline.trackSlider.video.track");
    let thumb = rect_of(&mut d, "timeline.trackSlider.video");
    let target_thumb = track_slider_thumb_height(target_height, bar.height(), window / slots);
    let drag_up = thumb.height() - target_thumb + 2.0;
    assert!(drag_up.abs() > 2.0, "the endpoint requires an actual outer-edge resize: {drag_up}");

    d.drag("timeline.trackSlider.video.topCircle", 0.5, drag_up - 48.0);
    let view = &d.app().ui.timeline;
    assert!((view.video_track_h - 100.0).abs() > 1.0, "video rows resized through the visible handle: {}", view.video_track_h);
    let snap_coordinate = (window + view.v_scroll + 1.0) / view.video_track_h;
    assert!((snap_coordinate - slots).abs() < 0.02, "the final video row snaps to the empty one-third slot: {snap_coordinate} vs {slots}");

    let layout = d.app().tl.layout.as_ref().expect("timeline layout after snap");
    let last_video = layout.rows.iter().filter(|row| row.kind == filmcraft_project::TrackKind::Video).max_by_key(|row| row.index).unwrap();
    let boundary_y = last_video.rect.min.y;
    let edit_x = layout.content.min.x + 180.0;
    let image_path = screenshot(&mut d, "video-empty-slot-snap");
    let image = image::open(&image_path).expect("rendered timeline screenshot").to_rgba8();
    let scale = image.width() as f32 / 1600.0;
    let x = (edit_x * scale).floor().clamp(0.0, image.width().saturating_sub(1) as f32) as u32;
    let y = (boundary_y * scale).round().clamp(0.0, image.height().saturating_sub(1) as f32) as u32;
    let pixels = [-1i32, 0, 1].map(|dy| {
        let py = (y as i32 + dy).clamp(0, image.height().saturating_sub(1) as i32) as u32;
        image.get_pixel(x, py).0
    });
    assert!(
        pixels.iter().all(|pixel| !(pixel[0] > 180 && pixel[1] > 180 && pixel[2] > 180)),
        "the video divider is not visibly white in the edit area around ({x}, {y}): {pixels:?}; screenshot {image_path:?}"
    );
}

#[test]
fn four_track_outer_snap_hides_the_physical_video_and_audio_dividers_without_cutting_audio_headers() {
    fn white_pixel_near(d: &mut Driver, name: &str, x: f32, y: f32, clip: egui::Rect) -> bool {
        let path = screenshot(d, name);
        let image = image::open(path).expect("rendered timeline screenshot").to_rgba8();
        let scale = image.width() as f32 / 1600.0;
        let px = (x * scale).round().clamp(0.0, image.width().saturating_sub(1) as f32) as u32;
        let py = (y * scale).round() as i32;
        (-1..=1).any(|dy| {
            let sample_f = (py + dy) as f32 / scale;
            if sample_f < clip.min.y || sample_f >= clip.max.y {
                return false;
            }
            let sample_y = (py + dy).clamp(0, image.height().saturating_sub(1) as i32) as u32;
            let pixel = image.get_pixel(px, sample_y).0;
            pixel[0] > 220 && pixel[1] > 220 && pixel[2] > 220
        })
    }

    // The demo has three tracks of each kind. Add one so both rendered panes contain exactly four.
    let mut video = Driver::open(demo_session(), builder().with_size(egui::vec2(1600.0, 1400.0)).with_pixels_per_point(1.0).wgpu());
    video.add_many_tracks(1);
    {
        let app = video.harness.state_mut();
        app.session.state.timeline_ui.track_slider_decouple = true;
        app.session.state.timeline_ui.track_slider_snap = true;
        app.session.state.timeline_ui.track_slider_smooth = false;
        app.ui.timeline.video_track_h = 100.0;
    }
    video.frames(4);
    let video_count = video.app().session.active_sequence().unwrap().video_tracks.len();
    assert_eq!(video_count, 4);
    let layout = video.app().tl.layout.as_ref().unwrap();
    let video_window = layout.split_y - layout.content.min.y;
    let video_slots = video_count as f32 + 1.0 / 3.0;
    let target_height = (video_window + 1.5) / (video_slots - 1.0);
    let bar = rect_of(&mut video, "timeline.trackSlider.video.track");
    let thumb = rect_of(&mut video, "timeline.trackSlider.video");
    let target_thumb = track_slider_thumb_height(target_height, bar.height(), video_window / video_slots);
    video.drag("timeline.trackSlider.video.topCircle", 0.5, thumb.height() - target_thumb - 46.0);
    let (video_edge, video_x, video_clip) = {
        let layout = video.app().tl.layout.as_ref().unwrap();
        let row = layout.rows.iter().filter(|row| row.kind == filmcraft_project::TrackKind::Video).max_by_key(|row| row.index).unwrap();
        (row.rect.min.y + 0.5, layout.content.min.x + 180.0, egui::Rect::from_min_max(layout.content.min, egui::pos2(layout.content.max.x, layout.split_y)))
    };
    assert!(
        !white_pixel_near(&mut video, "four-video-outer-edge", video_x, video_edge, video_clip),
        "the physical video row divider is hidden inside the video timeline clip after the four-track snap"
    );

    let mut audio = Driver::open(demo_session(), builder().with_size(egui::vec2(1600.0, 1400.0)).with_pixels_per_point(1.0).wgpu());
    audio.add_many_tracks(1);
    let audio_count = audio.app().session.active_sequence().unwrap().audio_tracks.len();
    assert_eq!(audio_count, 4);
    let audio_window = audio_window_height(&audio);
    let target_height = (audio_window + 0.5) / 4.0;
    {
        let app = audio.harness.state_mut();
        app.session.state.timeline_ui.track_slider_decouple = true;
        app.session.state.timeline_ui.track_slider_snap = true;
        app.session.state.timeline_ui.track_slider_smooth = false;
        app.ui.timeline.audio_track_h = target_height + 6.0;
        app.ui.timeline.a_scroll = 0.5;
    }
    audio.frames(4);
    let bar = rect_of(&mut audio, "timeline.trackSlider.audio.track");
    let thumb = rect_of(&mut audio, "timeline.trackSlider.audio");
    let target_thumb = track_slider_thumb_height(target_height, bar.height(), audio_window / (audio_count as f32 + 1.0 / 3.0));
    audio.drag("timeline.trackSlider.audio.bottomCircle", 0.5, target_thumb - thumb.height() + 2.0);
    let (audio_edge, audio_x, audio_top, audio_bottom, audio_clip) = {
        let layout = audio.app().tl.layout.as_ref().unwrap();
        let row = layout.rows.iter().filter(|row| row.kind == filmcraft_project::TrackKind::Audio).max_by_key(|row| row.index).unwrap();
        let top = layout.split_y + 5.0;
        let bottom = layout.content.max.y - 34.0;
        (
            row.rect.max.y,
            layout.content.min.x + 180.0,
            top,
            bottom,
            egui::Rect::from_min_max(egui::pos2(layout.content.min.x, top), egui::pos2(layout.content.max.x, bottom)),
        )
    };
    assert!(
        audio_edge >= audio_bottom + 0.5,
        "the rendered A4 bottom divider must clear the physical timeline edge: row edge {audio_edge}, timeline bottom {audio_bottom}"
    );
    assert!(
        !white_pixel_near(&mut audio, "four-audio-outer-edge", audio_x, audio_edge - 0.5, audio_clip),
        "the physical audio row divider is hidden inside the audio timeline clip after the four-track snap"
    );
    for id in ["timeline.track.A1.sourcePatch", "timeline.track.A2.sourcePatch"] {
        let rect = rect_of(&mut audio, id);
        assert!(rect.height() > 0.0 && rect.min.y >= audio_top && rect.max.y <= audio_bottom, "{id} remains fully visible with the outer-edge snap: {rect:?}");
    }

    // Regrab the opposite inner handle and snap to another row. Keep the A4 boundary's
    // physical screen position pinned while the inner edge changes detent.
    let fixed_audio_row_edge = audio_edge;
    let audio_anchor = (audio.app().ui.timeline.a_scroll + audio_window) / audio.app().ui.timeline.audio_track_h;
    let inner_detent = 3.0;
    let inner_target_height = (audio_window + 1.0) / (audio_anchor - inner_detent);
    let inner_target_thumb = track_slider_thumb_height(inner_target_height, bar.height(), audio_window / (audio_count as f32 + 1.0 / 3.0));
    let inner_thumb = rect_of(&mut audio, "timeline.trackSlider.audio");
    audio.drag("timeline.trackSlider.audio.topCircle", 0.5, inner_thumb.height() - inner_target_thumb + 2.0);
    let inner_actual = (audio.app().ui.timeline.a_scroll - 1.0) / audio.app().ui.timeline.audio_track_h;
    assert!((inner_actual - inner_detent).abs() < 0.02, "the inner audio edge reaches A3/A4 after the outer snap: {inner_actual}");
    let audio_row_edge_after = audio
        .app()
        .tl
        .layout
        .as_ref()
        .unwrap()
        .rows
        .iter()
        .filter(|row| row.kind == filmcraft_project::TrackKind::Audio)
        .max_by_key(|row| row.index)
        .unwrap()
        .rect
        .max
        .y;
    assert!(
        (audio_row_edge_after - fixed_audio_row_edge).abs() < 0.01,
        "snapping the inner audio edge moved the opposite physical A4 timeline boundary: {fixed_audio_row_edge} -> {audio_row_edge_after}"
    );
}

#[test]
fn resetting_one_track_control_keeps_its_sibling_bindings() {
    let mut d = Driver::demo();
    {
        let app = d.harness.state_mut();
        app.tl.track_slider_settings_pos = Some(egui::pos2(600.0, 220.0));
        app.session.shortcuts.set("timeline.trackSliderMirror", "Ctrl+K", None, false, true).expect("assign mirror shortcut");
        app.session.shortcuts.set("timeline.trackSliderExplode", "Ctrl+J", None, false, true).expect("assign explode shortcut");
        app.session.shortcuts.set("timeline.trackSliderAlternate", "Ctrl+U", None, false, true).expect("assign alternate shortcut");
        app.session.state.timeline_ui.track_control_mirror = "Ctrl + K".into();
        app.session.state.timeline_ui.track_control_explode = "Ctrl + J".into();
        app.session.state.timeline_ui.track_control_alternate_drag_speed = "Ctrl + U".into();
    }
    d.frames(4);

    let controls = rect_of(&mut d, "timeline.trackSlider.settings.controls");
    d.pointer_event(egui::Event::PointerMoved(controls.center()));
    d.frames(3);
    let reset_id = "timeline.trackSlider.settings.controlsFlyout.reset0";
    assert!(
        d.ok("ui.elements", json!({"prefix": reset_id})).as_array().is_some_and(|items| items.iter().any(|item| item["id"] == json!(reset_id))),
        "the reset control is available after opening the Controls flyout"
    );
    d.ok("ui.click", json!({"id": reset_id}));
    d.frames(3);

    let shortcuts = &d.app().session.shortcuts;
    assert_eq!(shortcuts.primary("timeline.trackSliderMirror").as_deref(), Some("Double Click"));
    assert_eq!(shortcuts.primary("timeline.trackSliderExplode").as_deref(), Some("Ctrl+J"));
    assert_eq!(shortcuts.primary("timeline.trackSliderAlternate").as_deref(), Some("Ctrl+U"));
    let settings = &d.app().session.state.timeline_ui;
    assert_eq!(settings.track_control_mirror, "Double Click");
    assert_eq!(settings.track_control_explode, "Ctrl + J");
    assert_eq!(settings.track_control_alternate_drag_speed, "Ctrl + U");
}

#[test]
fn resetting_scroll_track_rows_restores_ctrl_scroll_in_controls_flyout() {
    let mut d = Driver::demo();
    let app = d.harness.state_mut();
    app.tl.track_slider_settings_pos = Some(egui::pos2(600.0, 220.0));
    app.session.shortcuts.set_gesture("timeline.scrollTrackRows", "Alt + Scroll").expect("assign a custom row-scroll gesture");
    d.frames(4);

    let controls = rect_of(&mut d, "timeline.trackSlider.settings.controls");
    d.pointer_event(egui::Event::PointerMoved(controls.center()));
    d.frames(3);
    let reset_id = "timeline.trackSlider.settings.controlsFlyout.reset3";
    assert!(
        d.ok("ui.elements", json!({"prefix": reset_id})).as_array().is_some_and(|items| items.iter().any(|item| item["id"] == json!(reset_id))),
        "Scroll Track Rows exposes its reset control in the Controls flyout"
    );
    d.ok("ui.click", json!({"id": reset_id}));
    d.frames(3);

    assert_eq!(d.app().session.shortcuts.primary("timeline.scrollTrackRows").as_deref(), Some("Cmd+Scroll"));
    assert_eq!(d.app().session.state.timeline_ui.timeline_control_bindings[2], "Cmd+Scroll");
}

#[test]
fn slider_warnings_stay_above_both_settings_menus() {
    for (menu, warning_state, button) in [
        ("zoom", "timeline-right-click-dialog", "timeline.rightClickDialog.ok"),
        ("track", "timeline-right-click-dialog", "timeline.rightClickDialog.ok"),
        ("track", "timeline-snap-requires-decoupling", "timeline.trackSlider.snapRequiresDecoupling.ok"),
    ] {
        let mut d = Driver::demo();
        {
            let app = d.harness.state_mut();
            let pos = egui::pos2(670.0, 280.0);
            if menu == "zoom" {
                app.tl.zoombar_settings_pos = Some(pos);
            } else {
                app.tl.track_slider_settings_pos = Some(pos);
            }
        }
        d.harness.ctx.data_mut(|data| data.insert_temp(egui::Id::unique(warning_state), true));
        d.frames(4);

        assert!(
            d.ok("ui.elements", json!({"prefix": button})).as_array().is_some_and(|items| items.iter().any(|item| item["id"] == json!(button))),
            "the {warning_state} dialog is present above the {menu} settings menu"
        );
        d.ok("ui.click", json!({"id": button}));
        d.frames(2);
        assert!(!d.harness.ctx.data(|data| data.get_temp::<bool>(egui::Id::unique(warning_state)).unwrap_or(false)), "the warning button receives input");
    }
}

// Regression test for #703: the lines between the timeline's tracks were drawn in the timeline's own
// background colour, so they were invisible, and nothing marked the top of the highest video track.
#[test]
fn timeline_draws_visible_lines_between_tracks_and_above_the_top_video_track() {
    let mut d = Driver::demo();
    let (top, _) = d.labels();
    let separator = d.app().tokens.separator;
    let ruler = rect_of(&mut d, "timeline.ruler");
    let top_edge = rect_of(&mut d, &format!("timeline.track.{top}.sourcePatch"));
    let seq = d.app().session.active_sequence().unwrap();
    let tracks = seq.video_tracks.len() + seq.audio_tracks.len();
    // horizontal separator lines across the track area (the headers' own lines start left of the ruler)
    let mut ys: Vec<f32> = flat_shapes(&d)
        .into_iter()
        .filter_map(|s| match s {
            egui::Shape::LineSegment { points, stroke }
                if stroke.color == separator
                    && points[0].y == points[1].y
                    && points[0].x >= ruler.min.x - 1.0
                    && points[1].x - points[0].x > 200.0
                    && points[0].y > ruler.max.y =>
            {
                Some(points[0].y)
            }
            _ => None,
        })
        .collect();
    ys.sort_by(f32::total_cmp);
    ys.dedup_by(|a, b| (*a - *b).abs() < 0.1);
    assert!(ys.len() > tracks, "a line under each of the {tracks} tracks and one above the top video track, found {ys:?}");
    let first = ys[0];
    assert!((first - (top_edge.min.y - 1.0)).abs() < 1.5, "the first line ({first}) is at the top edge of the highest video track ({})", top_edge.min.y - 1.0);
}

// Regression test for #703: the playhead's head spanned the whole ruler and covered the markers and
// the timecode labels; it must be a short head on the tick row at the bottom of the ruler.
#[test]
fn playhead_head_is_short_and_sits_on_the_ruler_tick_row() {
    let mut d = Driver::demo();
    let playhead = d.app().tokens.playhead;
    let ruler = rect_of(&mut d, "timeline.ruler");
    let heads: Vec<egui::Rect> = flat_shapes(&d)
        .into_iter()
        .filter_map(|s| match s {
            egui::Shape::Path(p) if p.fill == playhead && p.points.len() == 5 => Some(egui::Rect::from_points(&p.points)),
            _ => None,
        })
        .filter(|r| r.max.y <= ruler.max.y + 1.0 && r.min.y >= ruler.min.y)
        .collect();
    assert_eq!(heads.len(), 1, "one playhead head over the ruler: {heads:?}");
    let head = heads[0];
    assert!(head.height() <= 14.0, "the head is {} tall, ruler is {}", head.height(), ruler.height());
    assert!(
        head.min.y >= ruler.max.y - 14.0,
        "the head starts at y={}, leaving the ruler's marker and label rows (above y={}) clear",
        head.min.y,
        ruler.max.y - 14.0
    );
}
