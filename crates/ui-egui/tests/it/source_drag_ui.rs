use super::support::step_repaint as step;
use egui_kittest::Harness;
use filmcraft_engine::Session;
use filmcraft_time::Tick;
use filmcraft_ui_egui::FilmcraftApp;
use filmcraft_ui_egui::panels::monitor::{self, Which};
use serde_json::json;

fn harness(item: u64) -> Harness<'static, FilmcraftApp> {
    let mut s = Session::default();
    // the demo's 1080p 23.976 clip doesn't match the empty 720p 24 fps sequence: these tests are
    // about the drag, so the Clip Mismatch Warning (clip_mismatch_ui.rs) stays out of the way
    s.prefs.timeline.clip_mismatch_warning = false;
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.execute("file.newSequence", json!({"name":"Drop test","width":1280,"height":720,"fps":24})).unwrap();
    s.execute("source.open", json!({"item":item})).unwrap();
    let mut h = crate::support::harness().with_size(egui::vec2(1600.0, 980.0)).build_eframe(move |cc| {
        filmcraft_ui_egui::framework::install_headless(&cc.egui_ctx);
        FilmcraftApp::new(s, &egui::Context::default())
    });
    for _ in 0..4 {
        step(&mut h);
    }
    h
}
fn pointer(h: &mut Harness<'static, FilmcraftApp>, pos: egui::Pos2, pressed: Option<bool>) {
    h.input_mut().events.push(egui::Event::PointerMoved(pos));
    if pressed == Some(true) {
        step(h); // Establish hover before pressing, as the live control-channel drag does.
    }
    if let Some(pressed) = pressed {
        h.input_mut().events.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE });
    }
    step(h);
}

fn control_rect(h: &Harness<'static, FilmcraftApp>, id: &str) -> egui::Rect {
    let tree = craft::ui::runtime::windows::WindowHost::of(&h.ctx).access_tree_view(egui::ViewportId::ROOT).expect("access tree");
    match tree.find_key(id).as_slice() {
        [node] => tree.bounds_of(*node).unwrap_or_else(|| panic!("no bounds for {id}")),
        nodes => panic!("expected one element for {id}, found {}", nodes.len()),
    }
}
fn has_control(h: &Harness<'static, FilmcraftApp>, id: &str) -> bool {
    let tree = craft::ui::runtime::windows::WindowHost::of(&h.ctx).access_tree_view(egui::ViewportId::ROOT).expect("access tree");
    !tree.find_key(id).is_empty()
}

fn drag(h: &mut Harness<'static, FilmcraftApp>, control: &str, audio: bool, change_marks: bool) {
    let from = control_rect(h, control).center();
    let panel = control_rect(h, "panel.Timeline");
    let row = control_rect(h, if audio { "timeline.track.A1.target" } else { "timeline.track.V1.target" });
    let to = egui::pos2(panel.min.x + h.state().ui.timeline.header_w + 60.0, row.center().y);
    pointer(h, from, Some(true));
    pointer(h, from + egui::vec2(0.0, 9.0), None);
    if change_marks {
        h.state_mut().session.execute("project.setMarks", json!({"item":5,"in":Tick::from_seconds_f64(8.0).0})).unwrap();
    }
    pointer(h, to, None);
    pointer(h, to, Some(false));
    for _ in 0..2 {
        step(h);
    }
}

#[test]
fn source_drag_controls_place_each_stream_choice_and_preserve_range() {
    for (control, audio, video_count, audio_count) in [("source.drag.video", false, 1, 0), ("source.drag.audio", true, 0, 1), ("source.drag.both", false, 1, 1)]
    {
        let mut h = harness(5);
        let start = Tick::from_seconds_f64(1.0);
        let out = Tick::from_seconds_f64(3.0);
        h.state_mut().session.execute("project.setMarks", json!({"item":5,"in":start.0,"out":out.0})).unwrap();
        step(&mut h);
        drag(&mut h, control, audio, false);
        let s = &h.state().session;
        let q = s.active_sequence().unwrap();
        assert_eq!(q.video_tracks.iter().map(|t| t.items.len()).sum::<usize>(), video_count, "{control}: {}", h.state().ui.status);
        assert_eq!(q.audio_tracks.iter().map(|t| t.items.len()).sum::<usize>(), audio_count, "{control}: {}", h.state().ui.status);
        for c in q.all_tracks().flat_map(|t| t.items.iter()) {
            assert_eq!(c.source_in, start);
        }
        if video_count == 1 && audio_count == 1 {
            assert!(q.video_tracks[0].items[0].link.is_some());
            assert_eq!(q.video_tracks[0].items[0].link, q.audio_tracks[0].items[0].link);
        }
    }
}

#[test]
fn drag_captures_marked_range_before_later_marker_changes() {
    let mut h = harness(5);
    let start = Tick::from_seconds_f64(1.0);
    h.state_mut().session.execute("project.setMarks", json!({"item":5,"in":start.0,"out":Tick::from_seconds_f64(3.0).0})).unwrap();
    step(&mut h);
    drag(&mut h, "source.drag.video", false, true);
    assert_eq!(h.state().session.active_sequence().unwrap().video_tracks[0].items[0].source_in, start);
}

#[test]
fn unmarked_clip_drags_full_length_without_creating_marks() {
    let mut h = harness(5);
    drag(&mut h, "source.picture", false, false);
    let s = &h.state().session;
    let c = &s.active_sequence().unwrap().video_tracks[0].items[0];
    assert_eq!(c.source_in, Tick::ZERO);
    assert_eq!(c.duration, s.active_sequence().unwrap().settings.frame_rate.snap_nearest(Tick::from_seconds_f64(18.0)));
    let m = s.project.item(filmcraft_engine::project::ItemId(5)).unwrap().as_media().unwrap();
    assert!(m.mark_in.is_none() && m.mark_out.is_none());
}

fn click(h: &mut Harness<'static, FilmcraftApp>, control: &str) {
    let at = control_rect(h, control).center();
    pointer(h, at, Some(true));
    pointer(h, at, Some(false));
    step(h);
}

/// The clips on the video and on the audio tracks.
fn clip_counts(h: &Harness<'static, FilmcraftApp>) -> (usize, usize) {
    let q = h.state().session.active_sequence().unwrap();
    (q.video_tracks.iter().map(|t| t.items.len()).sum(), q.audio_tracks.iter().map(|t| t.items.len()).sum())
}

/// Whether the button reads as pressed, as a push button that is on does.
fn is_pressed(h: &Harness<'static, FilmcraftApp>, id: &str) -> bool {
    let tree = craft::ui::runtime::windows::WindowHost::of(&h.ctx).access_tree_view(egui::ViewportId::ROOT).expect("access tree");
    tree.find_key(id).first().and_then(|node| tree.toggled_of(*node)) == Some(craft::behavior::Mixed::Same(true))
}

/// #1396, #2527: a click on Drag Video Only or Drag Audio Only limits a drag from the picture to that stream, the
/// button reads as pressed, and a second click brings both streams back.
#[test]
fn a_clicked_stream_button_limits_a_drag_from_the_picture() {
    for (control, other, audio, one) in [("source.drag.audio", "source.drag.video", true, (0, 1)), ("source.drag.video", "source.drag.audio", false, (1, 0))] {
        let mut h = harness(5);
        click(&mut h, control);
        assert_eq!(clip_counts(&h), (0, 0), "a click places nothing");
        assert!(is_pressed(&h, control) && !is_pressed(&h, other), "{control}");
        drag(&mut h, "source.picture", audio, false);
        assert_eq!(clip_counts(&h), one, "{control}: {}", h.state().ui.status);

        h.state_mut().session.execute("edit.undo", json!({})).unwrap();
        step(&mut h);
        click(&mut h, control);
        assert!(!is_pressed(&h, control), "{control}");
        drag(&mut h, "source.picture", false, false);
        assert_eq!(clip_counts(&h), (1, 1), "{control} clicked again: {}", h.state().ui.status);
    }
}

/// A choice made for one clip does not leave a clip without that stream undraggable.
#[test]
fn a_chosen_stream_the_next_source_lacks_does_not_block_its_drag() {
    let mut h = harness(5);
    click(&mut h, "source.drag.audio");
    let matte = h.state_mut().session.execute("file.newColorMatte", json!({"color": "#6d3be8", "seconds": 1})).unwrap()["item"].clone();
    h.state_mut().session.execute("source.open", json!({"item": matte})).unwrap();
    for _ in 0..2 {
        step(&mut h);
    }
    assert!(!is_pressed(&h, "source.drag.audio"), "a matte has no audio to limit the drag to");
    drag(&mut h, "source.picture", false, false);
    assert_eq!(clip_counts(&h), (1, 0), "{}", h.state().ui.status);
}

#[test]
fn audio_file_drag_places_only_audio() {
    let mut h = harness(11);
    drag(&mut h, "source.drag.audio", true, false);
    let q = h.state().session.active_sequence().unwrap();
    assert_eq!(q.video_tracks.iter().map(|t| t.items.len()).sum::<usize>(), 0);
    assert_eq!(q.audio_tracks[0].items.len(), 1);
}

#[test]
fn clear_in_out_shortcut_addresses_the_focused_monitor_and_is_undoable() {
    use filmcraft_engine::clip_ops::source_view;
    use filmcraft_engine::project::ItemId;
    use filmcraft_ui_egui::dock::PanelKind;
    let mut h = harness(5);
    let start = Tick::from_seconds_f64(1.0);
    let out = Tick::from_seconds_f64(3.0);
    h.state_mut().session.execute("project.setMarks", json!({"item":5,"in":start.0,"out":out.0})).unwrap();
    h.state_mut().session.execute("markers.markIn", json!({"time":start.0})).unwrap();
    h.state_mut().session.execute("markers.markOut", json!({"time":out.0})).unwrap();
    let before = h.state().session.project.to_json();
    let modifiers = egui::Modifiers { shift: true, command: true, ctrl: !cfg!(target_os = "macos"), mac_cmd: cfg!(target_os = "macos"), ..Default::default() };
    let press = |h: &mut Harness<'static, FilmcraftApp>| {
        h.input_mut().events.push(egui::Event::Key { key: egui::Key::X, physical_key: Some(egui::Key::X), pressed: true, repeat: false, modifiers });
        step(h);
        h.input_mut().events.push(egui::Event::Key { key: egui::Key::X, physical_key: Some(egui::Key::X), pressed: false, repeat: false, modifiers });
        step(h);
    };
    h.state_mut().ui.focused = PanelKind::Source;
    press(&mut h);
    let view = source_view(&h.state().session, ItemId(5)).unwrap();
    assert!(view.mark_in.is_none() && view.mark_out.is_none());
    assert_eq!(view.selected_range().duration, view.end - view.start);
    assert_eq!(h.state().session.active_sequence().unwrap().mark_in, Some(start));
    assert_eq!(h.state().session.active_sequence().unwrap().mark_out, Some(out));
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    assert_eq!(h.state().session.project.to_json(), before);
    h.state_mut().ui.focused = PanelKind::Program;
    press(&mut h);
    assert!(h.state().session.active_sequence().unwrap().mark_in.is_none());
    assert!(h.state().session.active_sequence().unwrap().mark_out.is_none());
    assert_eq!(source_view(&h.state().session, ItemId(5)).unwrap().mark_in, Some(start));
    h.state_mut().session.state.active_sequence = None;
    h.state_mut().ui.focused = PanelKind::Source;
    press(&mut h);
    assert!(source_view(&h.state().session, ItemId(5)).unwrap().mark_in.is_none());
    let cleared = h.state().session.project.to_json();
    for target in [json!("other"), json!(23), json!(null)] {
        assert!(h.state_mut().session.execute("markers.clearInOut", json!({"target":target})).is_err());
        assert_eq!(h.state().session.project.to_json(), cleared);
    }
}

fn marked_harness() -> Harness<'static, FilmcraftApp> {
    let mut h = harness(5);
    let view = filmcraft_engine::clip_ops::source_view(&h.state().session, filmcraft_engine::project::ItemId(5)).unwrap();
    h.state_mut().session.execute("project.setMarks", json!({"item":5,"in":view.rate.tick_of(48).0,"out":view.rate.tick_of(95).0})).unwrap();
    step(&mut h);
    h
}
fn marked_range(h: &Harness<'static, FilmcraftApp>) -> filmcraft_time::TimeRange {
    filmcraft_engine::clip_ops::source_view(&h.state().session, filmcraft_engine::project::ItemId(5)).unwrap().selected_range()
}
#[test]
fn range_handles_preview_then_commit_one_undo_step() {
    for id in ["source.range.in", "source.range.out", "source.range.body"] {
        let mut h = marked_harness();
        let original = marked_range(&h);
        let before = h.state().session.project.to_json();
        let from = control_rect(&h, id).center();
        let to = from + egui::vec2(35.0, 0.0);
        pointer(&mut h, from, Some(true));
        pointer(&mut h, to, None);
        assert_eq!(h.state().session.project.to_json(), before, "{id} must preview without editing");
        assert!(monitor::range_draft(h.state(), Which::Source).is_some(), "{id}: from={from:?}, source_time={:?}", h.state().session.state.source_playhead);
        pointer(&mut h, to, Some(false));
        let changed = marked_range(&h);
        assert_ne!(changed, original, "{id}: {}", h.state().ui.status);
        if id.ends_with("body") {
            assert_eq!(changed.duration, original.duration);
        }
        if id.ends_with("in") {
            assert_eq!(changed.end(), original.end());
        }
        if id.ends_with("out") {
            assert_eq!(changed.start, original.start);
        }
        h.state_mut().session.execute("edit.undo", json!({})).unwrap();
        assert_eq!(h.state().session.project.to_json(), before);
        h.state_mut().session.execute("edit.redo", json!({})).unwrap();
        assert_eq!(marked_range(&h), changed);
    }
}
#[test]
fn source_range_body_seeks_until_both_marks_are_explicit() {
    let in_mark = Tick::from_seconds_f64(2.0);
    let out_mark = Tick::from_seconds_f64(4.0);
    for (marks, expected_marks) in [
        (json!({"item":5,"in":null,"out":null}), (None, None)),
        (json!({"item":5,"in":in_mark.0,"out":null}), (Some(in_mark), None)),
        (json!({"item":5,"in":null,"out":out_mark.0}), (None, Some(out_mark))),
    ] {
        let mut h = marked_harness();
        assert_eq!(h.state().session.state.source_item, Some(filmcraft_engine::project::ItemId(5)));
        // Reuse the movable body's lane in this same view; incomplete ranges omit that automation key.
        let body_y = control_rect(&h, "source.range.body").center().y;
        h.state_mut().session.execute("project.setMarks", marks).unwrap();
        step(&mut h);
        let source = filmcraft_engine::clip_ops::source_view(&h.state().session, filmcraft_engine::project::ItemId(5)).unwrap();
        assert_eq!((source.mark_in, source.mark_out), expected_marks, "use the selected source's stored marks");
        let before = h.state().session.project.to_json();
        let source_time = h.state().session.state.source_playhead;
        assert!(has_control(&h, "source.range.in"), "the In endpoint remains available");
        assert!(has_control(&h, "source.range.out"), "the Out endpoint remains available");
        assert!(!has_control(&h, "source.range.body"), "an incomplete range must not advertise a movable body");
        let in_x = control_rect(&h, "source.range.in").center().x;
        let out_x = control_rect(&h, "source.range.out").center().x;
        let span = (out_x - in_x).abs();
        // Keep both pointer samples inside the visible range, including the narrower Out-only case.
        let from = egui::pos2((in_x + out_x) / 2.0, body_y);
        let to = from + egui::vec2(35.0_f32.min(span / 4.0), 0.0);
        assert!(span > 8.0, "the incomplete range has a usable visible band");
        pointer(&mut h, from, Some(true));
        pointer(&mut h, to, None);
        assert!(monitor::range_draft(h.state(), Which::Source).is_none(), "an incomplete range must not preview as a move");
        pointer(&mut h, to, Some(false));
        assert_eq!(h.state().session.project.to_json(), before, "body scrub must not create or move marks");
        assert_ne!(h.state().session.state.source_playhead, source_time, "the body remains a source seek target");
    }
}
#[test]
fn range_drag_escape_and_concurrent_edits_cancel_without_overwriting_marks() {
    for concurrent in [false, true] {
        let mut h = marked_harness();
        let before = h.state().session.project.to_json();
        let from = control_rect(&h, "source.range.in").center();
        let to = from + egui::vec2(35.0, 0.0);
        pointer(&mut h, from, Some(true));
        pointer(&mut h, to, None);
        if concurrent {
            h.state_mut().session.execute("project.setMarks", json!({"item":5,"in":null,"out":null})).unwrap();
        } else {
            h.input_mut().events.push(egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: Some(egui::Key::Escape),
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            });
        }
        step(&mut h);
        let current = h.state().session.project.to_json();
        pointer(&mut h, to, Some(false));
        assert_eq!(h.state().session.project.to_json(), current);
        if !concurrent {
            assert_eq!(current, before);
        }
    }
}
#[test]
fn range_move_clamps_to_media_bounds_and_keeps_duration() {
    for delta in [-3000.0, 3000.0] {
        let mut h = marked_harness();
        let before = marked_range(&h);
        let from = control_rect(&h, "source.range.body").center();
        let to = from + egui::vec2(delta, 0.0);
        pointer(&mut h, from, Some(true));
        pointer(&mut h, to, None);
        pointer(&mut h, to, Some(false));
        let after = marked_range(&h);
        let view = filmcraft_engine::clip_ops::source_view(&h.state().session, filmcraft_engine::project::ItemId(5)).unwrap();
        assert_eq!(after.duration, before.duration);
        assert!(after.start >= view.start && after.end() <= view.end);
    }
}
fn chord(h: &mut Harness<'static, FilmcraftApp>, key: egui::Key, shift: bool, primary: bool) {
    let modifiers = egui::Modifiers {
        shift,
        command: primary,
        ctrl: primary && !cfg!(target_os = "macos"),
        mac_cmd: primary && cfg!(target_os = "macos"),
        ..Default::default()
    };
    for pressed in [true, false] {
        h.input_mut().events.push(egui::Event::Key { key, physical_key: Some(key), pressed, repeat: false, modifiers });
        step(h);
    }
}
#[test]
fn source_marker_navigation_and_clear_shortcuts_leave_program_alone() {
    use filmcraft_ui_egui::dock::PanelKind;
    let mut h = marked_harness();
    h.state_mut().ui.focused = PanelKind::Source;
    let before = h.state().session.active_sequence().unwrap().clone();
    let program_time = h.state().session.playhead();
    chord(&mut h, egui::Key::I, true, false);
    assert_eq!(h.state().session.state.source_playhead, marked_range(&h).start);
    assert_eq!(h.state().session.playhead(), program_time);
    chord(&mut h, egui::Key::M, false, false);
    assert_eq!(filmcraft_engine::clip_ops::source_view(&h.state().session, filmcraft_engine::project::ItemId(5)).unwrap().markers.len(), 1);
    assert_eq!(h.state().session.active_sequence().unwrap(), &before);
    chord(&mut h, egui::Key::I, true, true);
    assert!(filmcraft_engine::clip_ops::source_view(&h.state().session, filmcraft_engine::project::ItemId(5)).unwrap().mark_in.is_none());
    chord(&mut h, egui::Key::O, true, true);
    assert!(filmcraft_engine::clip_ops::source_view(&h.state().session, filmcraft_engine::project::ItemId(5)).unwrap().mark_out.is_none());
    assert_eq!(h.state().session.active_sequence().unwrap(), &before);
    assert_eq!(h.state().session.playhead(), program_time);
}

/// I past the Source Out and O before the Source In, with the Source monitor focused, drop the
/// other mark: the range then runs to the end of the clip, or from its start. The sequence's marks
/// stay as they were.
#[test]
fn source_i_and_o_past_the_other_mark_clear_it() {
    use filmcraft_engine::{clip_ops::source_view, project::ItemId};
    use filmcraft_ui_egui::dock::PanelKind;
    let mut h = marked_harness();
    h.state_mut().ui.focused = PanelKind::Source;
    let before = h.state().session.active_sequence().unwrap().clone();
    let rate = source_view(&h.state().session, ItemId(5)).unwrap().rate;
    let late = rate.tick_of(120);
    h.state_mut().session.execute("source.setPlayhead", json!({"time":late.0})).unwrap();
    chord(&mut h, egui::Key::I, false, false);
    let view = source_view(&h.state().session, ItemId(5)).unwrap();
    assert_eq!((view.mark_in, view.mark_out), (Some(late), None), "I past the Out clears the Out");
    assert_eq!(marked_range(&h).end(), view.end, "the range runs to the end of the clip");
    let early = rate.tick_of(10);
    h.state_mut().session.execute("source.setPlayhead", json!({"time":early.0})).unwrap();
    chord(&mut h, egui::Key::O, false, false);
    let view = source_view(&h.state().session, ItemId(5)).unwrap();
    assert_eq!((view.mark_in, view.mark_out), (None, Some(early)), "O before the In clears the In");
    assert_eq!(marked_range(&h).start, view.start, "the range runs from the start of the clip");
    assert_eq!(h.state().session.active_sequence().unwrap(), &before);
}

#[test]
fn program_range_handles_share_behavior_and_leave_source_marks_alone() {
    use filmcraft_engine::{clip_ops::source_view, project::ItemId};
    use filmcraft_ui_egui::dock::PanelKind;
    for id in ["program.range.in", "program.range.out", "program.range.body"] {
        let mut h = marked_harness();
        h.state_mut()
            .session
            .execute("timeline.place", json!({"item":5,"sourceIn":0,"duration":Tick::from_seconds_f64(12.0).0,"video":true,"audio":true}))
            .unwrap();
        let seq = h.state().session.state.active_sequence.unwrap();
        let rate = h.state().session.active_sequence().unwrap().settings.frame_rate;
        h.state_mut().session.execute("project.setMarks", json!({"item":seq.0,"in":rate.tick_of(48).0,"out":rate.tick_of(95).0})).unwrap();
        h.state_mut().ui.focused = PanelKind::Program;
        step(&mut h);
        let original = source_view(&h.state().session, seq).unwrap().selected_range();
        let source = source_view(&h.state().session, ItemId(5)).unwrap().selected_range();
        let before = h.state().session.project.to_json();
        let source_time = h.state().session.state.source_playhead;
        let program_time = h.state().session.playhead();
        let from = control_rect(&h, id).center();
        let to = from + egui::vec2(35.0, 0.0);
        pointer(&mut h, from, Some(true));
        pointer(&mut h, to, None);
        assert_eq!(h.state().session.project.to_json(), before);
        pointer(&mut h, to, Some(false));
        let changed = source_view(&h.state().session, seq).unwrap().selected_range();
        assert_ne!(changed, original, "{id}: {}", h.state().ui.status);
        if id.ends_with("body") {
            assert_eq!(changed.duration, original.duration);
        }
        if id.ends_with("in") {
            assert_eq!(changed.end(), original.end());
        }
        if id.ends_with("out") {
            assert_eq!(changed.start, original.start);
        }
        assert_eq!(source_view(&h.state().session, ItemId(5)).unwrap().selected_range(), source);
        assert_eq!(h.state().session.state.source_playhead, source_time);
        assert_eq!(h.state().session.playhead(), program_time);
        h.state_mut().session.execute("edit.undo", json!({})).unwrap();
        assert_eq!(h.state().session.project.to_json(), before);
        h.state_mut().session.execute("edit.redo", json!({})).unwrap();
        assert_eq!(source_view(&h.state().session, seq).unwrap().selected_range(), changed);
    }
}
#[test]
fn program_range_draft_cancels_when_active_sequence_changes() {
    let mut h = marked_harness();
    h.state_mut().session.execute("timeline.place", json!({"item":5,"sourceIn":0,"duration":Tick::from_seconds_f64(12.0).0})).unwrap();
    let seq = h.state().session.state.active_sequence.unwrap();
    h.state_mut().session.execute("project.setMarks", json!({"item":seq.0,"in":Tick::from_seconds_f64(2.0).0,"out":Tick::from_seconds_f64(5.0).0})).unwrap();
    step(&mut h);
    let before = h.state().session.project.to_json();
    let from = control_rect(&h, "program.range.in").center();
    let to = from + egui::vec2(35.0, 0.0);
    pointer(&mut h, from, Some(true));
    pointer(&mut h, to, None);
    h.state_mut().session.state.active_sequence = None;
    step(&mut h);
    pointer(&mut h, to, Some(false));
    assert_eq!(h.state().session.project.to_json(), before);
}
