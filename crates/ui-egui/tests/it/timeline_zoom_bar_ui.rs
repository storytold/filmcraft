//! Headless UI tests of the Timeline zoom bar: thumb scrolling, edge zooming, custom Controls bindings, and cursor feedback.

use crate::support::{Drive, builder, demo_session, driver, f32x4, launch, screenshot, start};
use egui::CursorIcon;
use filmcraft_ui_egui::panels::timeline::{max_pps, max_scroll, timeline_extent};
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
            (v.pps - v.target_pps).abs() / v.target_pps.max(1e-6) < 0.0005 && (v.scroll - v.target_scroll).abs() < 1e-6,
            "Timeline did not settle: live zoom/scroll ({}, {}) target ({}, {})",
            v.pps,
            v.scroll,
            v.target_pps,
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

    /// Move a hidden pointer from its pin. The native warp is intentionally not included in this
    /// frame's event list: Windows may apply it without reporting a matching egui pointer event.
    fn move_pinned_to(&mut self, _pin: egui::Pos2, to: egui::Pos2) {
        self.harness.input_mut().events.push(egui::Event::PointerMoved(to));
        self.frames(1);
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
fn alternate_speed_timeline_drag_moves_right_and_back_without_one_to_one_motion() {
    let mut d = Driver::tall();
    d.app().session.state.timeline_ui.control_alternate_drag_speed = "Shift + Drag".into();
    d.ok("ui.set", json!({"timeline": {"scroll": 0.0}}));
    d.frames(3);
    let thumb = d.rect("timeline.zoomBar");
    let bar = d.rect("timeline.zoomBar.track");
    let start = egui::pos2(thumb[0] + thumb[2] * 0.5, thumb[1] + thumb[3] * 0.5);
    d.press(start.x, start.y);
    d.shift(true);
    d.frames(1);
    assert!(d.harness.ctx.input(|input| input.modifiers.shift), "the headless drag holds Shift");
    let pin = start + egui::vec2(8.0, 0.0);
    d.harness.input_mut().events.push(egui::Event::PointerMoved(pin));
    d.frames(1);

    assert!(d.app().tl.zoombar_cursor_lock.is_some(), "the active drag takes the cursor capture pin");
    let right = bar[0] + bar[2] - 1.0;
    let travel = right - pin.x;
    let steps = (travel / 16.0).ceil().max(1.0) as usize;
    let step_dx = travel / steps as f32;
    let mut previous_thumb_x = thumb[0];
    let mut previous_scroll = d.view().0;
    for step in 0..steps {
        // The cursor is pinned after every physical movement. Send a short move from the pin,
        // then separately deliver the idle and warp-only frames Windows may produce.
        d.move_pinned_to(pin, egui::pos2(pin.x + step_dx, pin.y));
        let current_scroll = d.view().0;
        let current_thumb = d.rect("timeline.zoomBar");
        assert!(d.app().tl.drag.is_some(), "the zoom-bar drag remains captured at step {step}");
        assert!(current_scroll + 1e-6 >= previous_scroll, "rightward input never moves the timeline left: {previous_scroll} -> {current_scroll}");
        assert!(current_thumb[0] + 0.1 >= previous_thumb_x, "rightward input never moves the thumb left: {previous_thumb_x} -> {}", current_thumb[0]);
        previous_scroll = current_scroll;
        previous_thumb_x = current_thumb[0];

        d.frames(1);
        assert!((d.view().0 - current_scroll).abs() < 1e-6, "idle frame {step} reapplied old mouse motion");
        if step % 2 == 1 {
            // Some Windows frames report the warp to the pin; others apply it silently. Exercise
            // both event orders while the next physical move remains the same pin-relative step.
            d.harness.input_mut().events.push(egui::Event::PointerMoved(pin));
            d.frames(1);
            assert!(d.app().tl.drag.is_some(), "the zoom-bar drag survives reported warp frame {step}");
            assert!((d.view().0 - current_scroll).abs() < 1e-6, "reported warp frame {step} changed the timeline scroll");
        }
    }
    assert_eq!(d.harness.output().platform_output.cursor_icon, CursorIcon::None, "the runtime hides the cursor for the active Shift drag");
    let moved_scroll = d.view().0;
    let track_width = d.rect("timeline.tracks")[2];
    assert!(moved_scroll > 0.0, "dragging from the left to the right side moves the timeline while the pointer is hidden");
    assert!(moved_scroll < max_scroll(d.seconds(), track_width, d.view().1), "Alternate Drag Speed keeps the timeline below a 1x edge-to-edge move");
    let moved_thumb = d.rect("timeline.zoomBar");
    assert!(moved_thumb[0] > thumb[0] + 1.0, "the zoom thumb follows the rightward drag: {} -> {}", thumb[0], moved_thumb[0]);
    assert!(moved_thumb[0] - thumb[0] < travel, "the zoom thumb moves slower than the mouse: {} points vs {travel} points", moved_thumb[0] - thumb[0]);
    assert!((bar[0] + bar[2] - moved_thumb[0] - moved_thumb[2]).abs() > 1.0, "the slow drag has not been treated as a 1x jump to the right edge");

    // Reverse the same physical path in short pinned deltas, with an idle and warp frame after
    // each one. This catches jumps or stale drag state on either half of the gesture.
    let mut previous_thumb_x = moved_thumb[0];
    for step in 0..steps {
        d.move_pinned_to(pin, egui::pos2(pin.x - step_dx, pin.y));
        let current_scroll = d.view().0;
        let current_thumb = d.rect("timeline.zoomBar");
        assert!(current_scroll <= previous_scroll + 1e-6, "leftward input never moves the timeline right: {previous_scroll} -> {current_scroll}");
        assert!(current_thumb[0] <= previous_thumb_x + 0.1, "leftward input never moves the thumb right: {previous_thumb_x} -> {}", current_thumb[0]);
        previous_scroll = current_scroll;
        previous_thumb_x = current_thumb[0];
        d.frames(1);
        assert!((d.view().0 - current_scroll).abs() < 1e-6, "idle reverse frame {step} reapplied old mouse motion");
        if step % 2 == 1 {
            d.harness.input_mut().events.push(egui::Event::PointerMoved(pin));
            d.frames(1);
            assert!(d.app().tl.drag.is_some(), "the reverse zoom drag survives reported warp frame {step}");
            assert!((d.view().0 - current_scroll).abs() < 1e-6, "reverse reported warp frame {step} changed the timeline scroll");
        }
    }
    let returned_scroll = d.view().0;
    assert!(returned_scroll < moved_scroll, "moving back reverses the hidden-cursor zoom drag: {moved_scroll} -> {returned_scroll}");
    assert!(returned_scroll.abs() < 1e-6, "moving back to the original pointer point restores the timeline view: {returned_scroll}");
    let returned_thumb = d.rect("timeline.zoomBar");
    assert!((returned_thumb[0] - thumb[0]).abs() < 1.0, "moving back to the left edge restores the thumb position: {} -> {}", thumb[0], returned_thumb[0]);

    d.shift(false);
    let back = pin;
    d.release(back.x, back.y);
    assert!(d.app().tl.zoombar_cursor_lock.is_none(), "releasing the drag relinquishes cursor capture");
}

fn zoom_edge_width_change(alternate: bool, left_edge: bool) -> f32 {
    let mut d = Driver::tall();
    d.ok("ui.set", json!({"timeline": {"scroll": 0.0}}));
    d.frames(3);
    if alternate {
        d.app().session.state.timeline_ui.control_alternate_drag_speed = "Shift + Drag".into();
    }
    let thumb = d.rect("timeline.zoomBar");
    let edge_x = if left_edge { thumb[0] + thumb[3] * 0.5 } else { thumb[0] + thumb[2] - thumb[3] * 0.5 };
    let start = egui::pos2(edge_x, thumb[1] + thumb[3] * 0.5);
    d.press(start.x, start.y);

    if alternate {
        d.shift(true);
        d.frames(1);
        let pin = start + egui::vec2(0.0, 8.0);
        d.harness.input_mut().events.push(egui::Event::PointerMoved(pin));
        d.frames(1);
        assert!(d.app().tl.zoombar_cursor_lock.is_some(), "the edge Shift drag captures the pointer");
        let direction = if left_edge { -1.0 } else { 1.0 };
        d.move_pinned_to(pin, pin + egui::vec2(direction * 80.0, 0.0));
        assert_eq!(d.cursor(), CursorIcon::None, "the edge Alternate Drag Speed hides the cursor");
        let after_move = d.rect("timeline.zoomBar")[2];
        d.frames(1);
        assert!((d.rect("timeline.zoomBar")[2] - after_move).abs() < 1e-4, "an idle frame cannot replay edge movement");
        d.harness.input_mut().events.push(egui::Event::PointerMoved(pin));
        d.frames(1);
        assert!((d.rect("timeline.zoomBar")[2] - after_move).abs() < 1e-4, "the native warp cannot replay edge movement");
        d.move_pinned_to(pin, pin + egui::vec2(-direction * 80.0, 0.0));
        assert!(
            (d.rect("timeline.zoomBar")[2] - thumb[2]).abs() < (after_move - thumb[2]).abs(),
            "reversing the hidden edge drag moves the zoom width back toward its start"
        );
    } else {
        let direction = if left_edge { -1.0 } else { 1.0 };
        d.move_to(start.x + direction * 80.0, start.y);
    }

    let change = (d.rect("timeline.zoomBar")[2] - thumb[2]).abs();
    if alternate {
        d.shift(false);
    }
    d.release(start.x, start.y);
    change
}

#[test]
fn alternate_speed_slows_both_timeline_zoom_edge_circles() {
    for left_edge in [true, false] {
        let slow = zoom_edge_width_change(true, left_edge);
        let normal = zoom_edge_width_change(false, left_edge);
        assert!(
            slow > 0.0 && slow < normal,
            "{} zoom edge changes less with Alternate Drag Speed: {slow} < {normal}",
            if left_edge { "left" } else { "right" }
        );
    }
}

#[test]
fn maximum_alternate_speed_keeps_timeline_middle_and_both_edges_moving() {
    for handle in ["middle", "leftCircle", "rightCircle"] {
        let mut d = Driver::tall();
        d.app().session.state.timeline_ui.control_alternate_drag_speed = "Shift + Drag".into();
        d.app().session.state.timeline_ui.shift_drag_speed = 50.0;
        d.app().session.state.timeline_ui.shift_drag_custom = true;
        d.ok("ui.set", json!({"timeline": {"pps": 50.0, "scroll": 0.0}}));
        d.frames(4);
        assert_eq!(d.app().session.state.timeline_ui.shift_drag_speed, 50.0, "the timeline Alternate Drag Speed setting is at its maximum");

        let thumb = d.rect("timeline.zoomBar");
        let rail = d.rect("timeline.zoomBar.track");
        let edge = handle != "middle";
        let left = handle == "leftCircle";
        let start = if !edge {
            egui::pos2(thumb[0] + thumb[2] * 0.55, thumb[1] + thumb[3] * 0.5)
        } else {
            egui::pos2(if left { thumb[0] + thumb[3] * 0.5 } else { thumb[0] + thumb[2] - thumb[3] * 0.5 }, thumb[1] + thumb[3] * 0.5)
        };
        d.press(start.x, start.y);
        let pin = start + egui::vec2(8.0, 0.0);
        d.move_to(pin.x, pin.y);
        d.shift(true);
        d.frames(1);
        assert!(d.app().tl.zoombar_cursor_lock.is_some(), "the maximum-speed {handle} drag captures its pin");

        let before = d.rect("timeline.zoomBar");
        let before_scroll = d.view().0;
        let direction = if left { -1.0 } else { 1.0 };
        let physical_step = 1.0;
        let target = if edge { pin + egui::vec2(direction * physical_step, 0.0) } else { pin + egui::vec2(physical_step, 0.0) };
        d.move_pinned_to(pin, target);
        let moved = d.rect("timeline.zoomBar");
        let moved_scroll = d.view().0;
        let changed = if edge { f64::from((moved[2] - before[2]).abs()) } else { (moved_scroll - before_scroll).abs() };
        assert!(changed > 0.01, "maximum-speed timeline {handle} input moves its control: {before:?} -> {moved:?}, scroll {before_scroll} -> {moved_scroll}");
        assert!(
            changed < if edge { f64::from(rail[2]) } else { max_scroll(d.seconds(), d.rect("timeline.tracks")[2], d.view().1) },
            "one maximum-speed {handle} step does not jump across the entire control"
        );

        let reverse = if edge { pin - egui::vec2(direction * physical_step, 0.0) } else { pin - egui::vec2(physical_step, 0.0) };
        d.move_pinned_to(pin, reverse);
        let returned = d.rect("timeline.zoomBar");
        let returned_scroll = d.view().0;
        assert!(
            if edge {
                (returned[2] - before[2]).abs() < (moved[2] - before[2]).abs()
            } else {
                (returned_scroll - before_scroll).abs() < (moved_scroll - before_scroll).abs()
            },
            "reversing maximum-speed {handle} movement returns the timeline toward its starting state"
        );
        d.shift(false);
        d.release(pin.x, pin.y);
    }
}

#[test]
fn timeline_zoom_edge_circles_move_as_mirrored_handles_from_maximum_zoom_to_full_timeline() {
    let mut d = Driver::tall();
    d.app().session.state.timeline_ui.playhead_centering = false;
    d.app().session.state.timeline_ui.max_zoom_seconds = 0.05;
    d.app().session.state.timeline_ui.max_zoom_custom = true;
    let content_width = d.rect("timeline.tracks")[2];
    let rail = d.rect("timeline.zoomBar.track");
    let duration = timeline_extent(d.seconds());
    let max_pps = max_pps(content_width, 0.05);
    let visible_seconds = f64::from(content_width) / max_pps;
    let start_scroll = ((duration - visible_seconds).max(0.0)) / 2.0;
    d.ok("ui.set", json!({"timeline": {"pps": max_pps, "scroll": start_scroll}}));
    d.frames(8);

    let initial_thumb = d.rect("timeline.zoomBar");
    assert!(initial_thumb[2] < rail[2] * 0.1, "test starts at the configured maximum zoom: thumb {initial_thumb:?}, rail {rail:?}");
    let initial_left_edge = initial_thumb[0];
    let initial_right_edge = initial_thumb[0] + initial_thumb[2];
    let initial_center = (initial_left_edge + initial_right_edge) / 2.0;
    assert!((initial_center - (rail[0] + rail[2] / 2.0)).abs() < 1.0, "maximum zoom starts centered on the timeline: {initial_center} vs {rail:?}");

    let start = egui::pos2(initial_left_edge + initial_thumb[3] / 2.0, initial_thumb[1] + initial_thumb[3] / 2.0);
    d.press(start.x, start.y);

    let mut pointer_x = start.x;
    let mut last_thumb = initial_thumb;
    let mut verified_edge_capture = false;
    while pointer_x > rail[0] + 12.0 {
        pointer_x = (pointer_x - 8.0).max(rail[0] + 12.0);
        d.harness.input_mut().events.push(egui::Event::PointerMoved(egui::pos2(pointer_x, start.y)));
        d.frames(1);
        if !verified_edge_capture {
            assert!(matches!(d.app().tl.drag, Some(filmcraft_ui_egui::panels::timeline::Drag::ZoomBar { mode: 1, .. })), "the test grabs the left edge circle");
            verified_edge_capture = true;
        }

        let thumb = d.rect("timeline.zoomBar");
        let pointer_movement = pointer_x - start.x;
        let left_movement = thumb[0] - initial_left_edge;
        let right_movement = thumb[0] + thumb[2] - initial_right_edge;
        assert!(thumb[2] > last_thumb[2], "each outward pointer step must widen the zoom window: {last_thumb:?} -> {thumb:?}");
        assert!(
            (left_movement - pointer_movement).abs() < 1.0,
            "the grabbed edge follows the pointer at each step: pointer {pointer_movement}, edge {left_movement}, thumb {thumb:?}"
        );
        assert!(
            (left_movement + right_movement).abs() < 1.0,
            "the opposite edge moves equally in the opposite direction at each step: left {left_movement}, right {right_movement}"
        );
        last_thumb = thumb;
    }

    pointer_x = rail[0] + 4.0;
    d.harness.input_mut().events.push(egui::Event::PointerMoved(egui::pos2(pointer_x, start.y)));
    d.frames(1);
    let expanded_thumb = d.rect("timeline.zoomBar");
    assert!((expanded_thumb[0] - rail[0]).abs() < 1.0, "the outward drag reaches the full-timeline zoom limit: {expanded_thumb:?}, rail {rail:?}");
    assert!(
        (expanded_thumb[0] + expanded_thumb[2] - (rail[0] + rail[2])).abs() < 1.0,
        "the opposite edge reaches the other side of the rail equally: {expanded_thumb:?}, rail {rail:?}"
    );
    d.release(d.pointer.x, d.pointer.y);
}

#[test]
fn timeline_zoom_edge_circles_keep_the_actual_view_center_across_slider_positions() {
    let mut d = Driver::tall();
    d.app().session.state.timeline_ui.playhead_centering = false;
    let view_width = d.rect("timeline.tracks")[2];
    for pps in [50.0, 100.0, 200.0] {
        let total_scroll = max_scroll(d.seconds(), view_width, pps);
        d.ok("ui.set", json!({"timeline": {"pps": pps, "scroll": 0.0}}));
        d.frames(8);
        let rail = d.rect("timeline.zoomBar.track");
        let start_thumb = d.rect("timeline.zoomBar");
        let rail_center = rail[0] + rail[2] / 2.0;
        let positions = [
            (rail[0] + rail[2] / 3.0, "one-third"),
            (rail_center - 10.0, "10 points before midpoint"),
            (rail_center + 10.0, "10 points after midpoint"),
            (rail[0] + rail[2] * 2.0 / 3.0, "two-thirds"),
        ];

        for (target_center, position_name) in positions {
            let travel = (rail[2] - start_thumb[2]).max(1.0);
            let scroll_fraction = ((target_center - rail[0] - start_thumb[2] / 2.0) / travel).clamp(0.0, 1.0);
            for drag_right_edge in [false, true] {
                d.ok("ui.set", json!({"timeline": {"pps": pps, "scroll": total_scroll * f64::from(scroll_fraction)}}));
                d.frames(8);
                assert!(!d.app().session.state.timeline_ui.playhead_centering, "Playhead Centering stays disabled during this regression case");

                let (scroll_before, pps_before, ..) = d.view();
                let visible_before = f64::from(view_width) / pps_before;
                let center_before = scroll_before + visible_before / 2.0;
                let initial = d.rect("timeline.zoomBar");
                let actual_thumb_center = initial[0] + initial[2] / 2.0;
                assert!(
                    (actual_thumb_center - target_center).abs() < 1.5,
                    "the test places the {pps}x thumb at {position_name}: {actual_thumb_center} vs {target_center}"
                );

                let edge_x = if drag_right_edge { initial[0] + initial[2] - initial[3] / 2.0 } else { initial[0] + initial[3] / 2.0 };
                let start = egui::pos2(edge_x, initial[1] + initial[3] / 2.0);
                d.press(start.x, start.y);
                let direction = if drag_right_edge { 1.0 } else { -1.0 };
                for step in 1..=6 {
                    let pointer_delta = direction * step as f32 * 8.0;
                    let pointer = egui::pos2(start.x + pointer_delta, start.y);
                    d.harness.input_mut().events.push(egui::Event::PointerMoved(pointer));
                    d.pointer = pointer;
                    d.frames(1);

                    let thumb = d.rect("timeline.zoomBar");
                    let timeline = &d.app().ui.timeline;
                    let scroll = timeline.scroll;
                    let current_pps = timeline.pps;
                    let visible = f64::from(view_width) / current_pps;
                    let center = scroll + visible / 2.0;
                    let left_time_delta = scroll - scroll_before;
                    let right_time_delta = (scroll + visible) - (scroll_before + visible_before);
                    assert!(
                        thumb[2] > initial[2],
                        "the dragged edge circle zooms out the actual timeline from {position_name} at {pps}x: {initial:?} -> {thumb:?}"
                    );
                    assert!(visible > visible_before, "the actual Timeline view widens from {position_name} at {pps}x: {visible_before} -> {visible}");
                    assert!(
                        (left_time_delta + right_time_delta).abs() < 1e-6,
                        "the visible timeline expands equally around one fixed time center from {position_name} at {pps}x: left {left_time_delta}s, right {right_time_delta}s"
                    );
                    assert!(
                        (center - center_before).abs() < 1e-6,
                        "the editor's visible timeline center does not translate from {position_name} at {pps}x: {center_before}s -> {center}s"
                    );
                }
                d.release(d.pointer.x, d.pointer.y);
            }
        }
    }
}

#[test]
fn increasing_maximum_zoom_level_expands_the_actual_view_around_its_center() {
    let mut d = Driver::tall();
    d.app().session.state.timeline_ui.playhead_centering = false;
    d.app().session.state.timeline_ui.max_zoom_seconds = 0.05;
    d.app().session.state.timeline_ui.max_zoom_custom = true;
    let width = d.rect("timeline.tracks")[2];
    let duration = d.seconds();
    let pps = max_pps(width, 0.05);
    let scroll_range = max_scroll(duration, width, pps);
    d.ok("ui.set", json!({"timeline": {"pps": pps, "scroll": scroll_range * (2.0 / 3.0)}}));
    d.frames(8);

    let (scroll_before, pps_before, ..) = d.view();
    let visible_before = f64::from(width) / pps_before;
    let center_before = scroll_before + visible_before / 2.0;

    d.app().session.state.timeline_ui.max_zoom_seconds = 1.0;
    d.frames(8);

    let timeline = &d.app().ui.timeline;
    let visible_after = f64::from(width) / timeline.pps;
    let center_after = timeline.scroll + visible_after / 2.0;
    assert!(timeline.pps < pps_before, "raising the minimum visible duration zooms out: {pps_before} -> {}", timeline.pps);
    assert!(visible_after > visible_before, "the visible Timeline range expands: {visible_before} -> {visible_after}");
    assert!((center_after - center_before).abs() < 1e-6, "the view expands evenly around its previous time center: {center_before} -> {center_after}");
}

#[test]
fn double_click_centers_on_playhead_and_backslash_matches_triple_click() {
    let mut by_shortcut = Driver::tall();
    by_shortcut.app().session.state.timeline_ui.smooth_animations = false;
    by_shortcut.app().ui.focused = filmcraft_ui_egui::dock::PanelKind::Timeline;
    by_shortcut.ok("ui.set", json!({"timeline": {"pps": 50.0, "scroll": 5.0}}));
    by_shortcut.frames(3);
    by_shortcut.ok("ui.key", json!({"key": "\\"}));
    by_shortcut.frames(3);
    let (shortcut_scroll, shortcut_pps, ..) = by_shortcut.view();
    let width = by_shortcut.rect("timeline.tracks")[2];
    let duration = timeline_extent(by_shortcut.seconds());
    let expected_pps = (f64::from(width) / duration).min(max_pps(width, by_shortcut.app().session.state.timeline_ui.max_zoom_secs()));
    assert_eq!(shortcut_scroll, 0.0, "the backslash shortcut starts the view at the sequence beginning");
    assert!((shortcut_pps - expected_pps).abs() < 1e-9, "backslash fits the full sequence: {shortcut_pps} vs {expected_pps}");

    let mut by_double_click = Driver::tall();
    by_double_click.app().session.state.timeline_ui.smooth_animations = false;
    by_double_click.exec("playhead.set", json!({"timecode": "00:01:05:00"}));
    by_double_click.ok("ui.set", json!({"timeline": {"pps": 200.0, "scroll": 0.0}}));
    by_double_click.frames(3);
    assert_eq!(by_double_click.app().session.shortcuts.primary("timeline.sliderCenter").as_deref(), Some("Double Click"));
    let double_bar = by_double_click.rect("timeline.zoomBar");
    let double_point = egui::pos2(double_bar[0] + double_bar[2] / 2.0, double_bar[1] + double_bar[3] / 2.0);
    let double_time = by_double_click.harness.ctx.input(|input| input.time);
    for index in 0..2 {
        let events = &mut by_double_click.harness.input_mut().events;
        events.push(egui::Event::PointerMoved(double_point));
        events.push(egui::Event::PointerButton { pos: double_point, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
        events.push(egui::Event::PointerButton { pos: double_point, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
        by_double_click.harness.input_mut().time = Some(double_time + index as f64 * 0.1);
        by_double_click.frames(1);
    }
    by_double_click.frames(3);
    let (_, centered_pps, ..) = by_double_click.view();
    let centered_scroll = by_double_click.app().ui.timeline.target_scroll;
    let content_width = by_double_click.rect("timeline.tracks")[2];
    let view_center = centered_scroll + f64::from(content_width) / centered_pps / 2.0;
    let playhead_time = by_double_click.app().session.playhead().seconds();
    assert!((view_center - playhead_time).abs() < 1e-6, "double click centers the actual editor view on the playhead: {view_center} vs {playhead_time}");

    let mut by_triple_click = Driver::tall();
    by_triple_click.app().session.state.timeline_ui.smooth_animations = false;
    by_triple_click.ok("ui.set", json!({"timeline": {"pps": 50.0, "scroll": 5.0}}));
    by_triple_click.frames(3);
    assert_eq!(by_triple_click.app().session.shortcuts.primary("timeline.sliderExplode").as_deref(), Some("Triple Click"));
    let bar = by_triple_click.rect("timeline.zoomBar");
    let point = egui::pos2(bar[0] + bar[2] / 2.0, bar[1] + bar[3] / 2.0);
    let start_time = by_triple_click.harness.ctx.input(|input| input.time);
    for index in 0..3 {
        let events = &mut by_triple_click.harness.input_mut().events;
        events.push(egui::Event::PointerMoved(point));
        events.push(egui::Event::PointerButton { pos: point, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
        events.push(egui::Event::PointerButton { pos: point, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
        by_triple_click.harness.input_mut().time = Some(start_time + index as f64 * 0.1);
        by_triple_click.frames(1);
    }
    by_triple_click.frames(3);
    let (triple_scroll, triple_pps, ..) = by_triple_click.view();
    assert_eq!(triple_scroll, shortcut_scroll, "triple-click and backslash set the same left edge");
    assert_eq!(triple_pps, shortcut_pps, "triple-click and backslash produce exactly the same zoom");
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

    let view_width = f64::from(d.rect("timeline.tracks")[2]);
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
    let pps_before = d.view().1;
    d.ok("ui.drag", json!({"from": {"x": jumped[0] + jumped[2] - 3.0, "y": y}, "to": {"x": jumped[0] + jumped[2] + 60.0, "y": y}, "steps": 8}));
    d.frames(3);
    let pps = d.view().1;
    assert!(pps < pps_before, "the right handle zooms out: {pps_before} -> {pps}");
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
fn zoom_bar_end_handles_keep_the_pointer_when_clicked() {
    for side in ["left", "right"] {
        let mut d = Driver::tall();
        let (thumb, _, y) = zoom_bar_at_start(&mut d);
        let x = if side == "left" { thumb[0] + 3.0 } else { thumb[0] + thumb[2] - 3.0 };
        d.move_to(x, y);
        assert_eq!(d.cursor(), CursorIcon::PointingHand, "{side} edge circle before click");
        d.press(x, y);
        assert_eq!(d.cursor(), CursorIcon::PointingHand, "{side} edge circle while clicked");
        d.release(x, y);
    }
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

#[test]
fn pending_zoom_setting_change_flushes_after_its_popup_stops_drawing() {
    let mut d = Driver::demo();
    let before = d.app().session.view_epoch;
    let key = egui::Id::unique("tl-zoombar-view-pending");
    let document_epoch = d.app().session.document_epoch;
    d.harness.ctx.data_mut(|data| data.insert_temp(key, document_epoch));
    let pos = egui::pos2(30.0, 30.0);
    d.harness.input_mut().events.extend([
        egui::Event::PointerMoved(pos),
        egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE },
    ]);
    d.frames(1);
    assert_eq!(d.app().session.view_epoch, before, "the setting is not committed before its drag ends");
    assert_eq!(d.harness.ctx.data(|data| data.get_temp::<u64>(key)), Some(document_epoch));

    d.harness.input_mut().events.push(egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: egui::Modifiers::NONE,
    });
    d.frames(1);
    assert_eq!(d.app().session.view_epoch, before + 1, "the app UI pass commits the pending view change even when the settings popup is not drawn");
    assert_eq!(d.harness.ctx.data(|data| data.get_temp::<u64>(key)), None);
}
