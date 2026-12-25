//! Dragging clips previews the transitions the drop will carry, exactly as the drop re-adds them
//! (`edit::move_items`): a fade follows its clip, a cut transition travels with its clips only
//! when every one of them moves — dragging a clip out from under one side of a cut leaves the
//! transition where it was until the release deletes it (Premiere) — an Option-drag adds a
//! traveling copy while the original stays.

use crate::support::{Drive, Launch, builder, demo_session, egui_rect, with_snapshots};
use egui::{Event, Modifiers, PointerButton, Pos2, Rect, pos2};
use filmcraft_engine::Session;
use serde_json::json;

crate::support::driver!(pub(super) Driver);

impl Driver {
    pub(super) fn pointer(&mut self, pos: Pos2, pressed: Option<bool>) {
        self.pointer_with_modifiers(pos, pressed, Modifiers::NONE);
    }

    fn pointer_with_modifiers(&mut self, pos: Pos2, pressed: Option<bool>, modifiers: Modifiers) {
        self.harness.input_mut().events.push(Event::PointerMoved(pos));
        if let Some(pressed) = pressed {
            self.harness.input_mut().events.push(Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers });
        }
        self.frames(1);
    }

    pub(super) fn rect(&mut self, id: &str) -> Rect {
        egui_rect(self.expect_rect(id))
    }

    /// The active sequence now.
    pub(super) fn sequence(&mut self) -> filmcraft_project::Sequence {
        self.app().session.active_sequence().unwrap().clone()
    }
}

/// `session` in the usual window (wgpu when snapshots are on) after its first frames, the Timeline
/// at 60 px a second.
pub(super) fn zoomed(session: Session) -> Driver {
    let mut d = Driver::open(session, with_snapshots(builder()));
    // The view fits a newly opened sequence in its first shown pass; set the test zoom after it.
    d.frames(1);
    d.app().ui.timeline.time.points_per_second = 60.0;
    d.frames(1);
    d
}

/// A sequence with a fade-in (cross dissolve) on the single clip at 0..48f.
pub(super) fn harness() -> Driver {
    let mut s = demo_session();
    s.execute("file.newSequence", json!({"name":"Transition move","fps":24})).unwrap();
    let rate = s.sequence_rate();
    s.execute("timeline.place", json!({"item":5,"time":rate.tick_of(0).0,"duration":rate.tick_of(48).0})).unwrap();
    let clip = s.active_sequence().unwrap().video_tracks[0].items[0].id;
    s.execute("effects.apply", json!({"effect": "cross_dissolve", "clip": clip.0, "edge": "in"})).unwrap();
    zoomed(s)
}

/// XYZ with a cut transition on each cut: X↔Y and Y↔Z.
fn harness_xyz() -> Driver {
    let mut s = demo_session();
    s.execute("file.newSequence", json!({"name":"Transition move","fps":24})).unwrap();
    let rate = s.sequence_rate();
    for (at, frames) in [(0, 48), (48, 48), (96, 48)] {
        s.execute("timeline.place", json!({"item":5,"time":rate.tick_of(at).0,"duration":rate.tick_of(frames).0})).unwrap();
    }
    let seq = s.active_sequence().unwrap().clone();
    let (y, z) = (seq.video_tracks[0].items[1].id, seq.video_tracks[0].items[2].id);
    for clip in [y, z] {
        s.execute("effects.apply", json!({"effect": "cross_dissolve", "clip": clip.0, "edge": "in"})).unwrap();
    }
    zoomed(s)
}

/// XYZ with cut transitions on both cuts: dragging YZ leaves the X↔Y transition where it is
/// while dragging (a preview of the drop that deletes it, as in Premiere) and the Y↔Z one
/// travels with the pair.
#[test]
fn dragging_two_clips_drops_the_transition_on_the_cut_that_stayed() {
    let mut d = harness_xyz();
    let q0 = d.sequence();
    let (x0, y0, z0) = (q0.video_tracks[0].items[0].clone(), q0.video_tracks[0].items[1].clone(), q0.video_tracks[0].items[2].clone());
    let (xy0, yz0) = (q0.video_tracks[0].transitions[0].clone(), q0.video_tracks[0].transitions[1].clone());
    d.exec("timeline.select", json!({"clips": [y0.id.0, z0.id.0]}));
    d.frames(1);
    let y_rect = d.rect(&format!("timeline.clip.{}", y0.id.0));
    let xy_rect = d.rect(&format!("timeline.transition.{}", xy0.id.0));
    let yz_rect = d.rect(&format!("timeline.transition.{}", yz0.id.0));
    let gap_before = yz_rect.min.x - y_rect.min.x;
    let y_center = y_rect.center().y;
    // press in the middle of Y, clear of both transition bands and the edge zones
    let x0p = y_rect.left() + 60.0;
    d.pointer(pos2(x0p, y_center), Some(true));
    for i in 1..=6 {
        d.pointer(pos2(x0p + 20.0 * i as f32, y_center), None);
    }
    // mid-drag: the X↔Y transition stays on its cut (the drop will remove it), the Y↔Z one
    // follows the pair
    assert_eq!(d.rect(&format!("timeline.transition.{}", xy0.id.0)), xy_rect, "the X↔Y transition stays on its cut while dragging");
    let gap_mid = d.rect(&format!("timeline.transition.{}", yz0.id.0)).min.x - d.rect(&format!("timeline.clip.{}", y0.id.0)).min.x;
    assert!((gap_mid - gap_before).abs() < 1.0, "Y↔Z transition lagged: gap {gap_before} -> {gap_mid}");
    d.pointer(pos2(x0p + 140.0, y_center), Some(false));
    let q1 = d.sequence();
    let (x1, y1, z1) = (q1.video_tracks[0].items[0].clone(), q1.video_tracks[0].items[1].clone(), q1.video_tracks[0].items[2].clone());
    assert_eq!(x1.start, x0.start, "X is not part of the drag");
    assert_eq!(y1.start.0 - y0.start.0, z1.start.0 - z0.start.0, "Y and Z moved together");
    assert_eq!(q1.video_tracks[0].transitions.len(), 1, "the X↔Y transition was dropped with the move");
    assert!(!q1.video_tracks[0].transitions.iter().any(|t| t.id == xy0.id), "its id is gone");
    let yz1 = &q1.video_tracks[0].transitions[0];
    assert_eq!(yz1.start.0 - yz0.start.0, y1.start.0 - y0.start.0, "the Y↔Z transition traveled with the pair");
}

/// Option-drag copies the clip and its fade: the original keeps its transition at home, the copy
/// shows a ghost beside it while dragging and keeps its own transition on the drop.
#[test]
fn option_drag_copies_show_a_ghost_transition_with_the_copy() {
    let mut d = harness();
    let q0 = d.sequence();
    let a0 = q0.video_tracks[0].items[0].clone();
    let tr0 = q0.video_tracks[0].transitions[0].clone();
    let a_rect = d.rect(&format!("timeline.clip.{}", a0.id.0));
    let tr_rect = d.rect(&format!("timeline.transition.{}", tr0.id.0));
    let y = a_rect.center().y;
    // The button events carry their own modifiers, including on release.
    let option = Modifiers { alt: true, ..Default::default() };
    d.harness.input_mut().events.push(Event::ModifiersChanged(option));
    let x0 = a_rect.left() + 110.0; // clear of the fade band and the edge zones
    d.pointer_with_modifiers(pos2(x0, y), Some(true), option);
    for i in 1..=6 {
        d.pointer(pos2(x0 + 20.0 * i as f32, y), None);
    }
    // a ghost transition beside the copy; the original stays exactly where it was
    let ghost = d.rect(&format!("timeline.transition.{}.copy", tr0.id.0));
    assert_eq!(d.rect(&format!("timeline.transition.{}", tr0.id.0)), tr_rect, "the original transition stays at home");
    assert!((ghost.min.x - tr_rect.min.x) > 60.0, "ghost {ghost:?} did not follow the copy from {tr_rect:?}");
    d.pointer_with_modifiers(pos2(x0 + 140.0, y), Some(false), option);
    d.harness.input_mut().events.push(Event::ModifiersChanged(Modifiers::NONE));
    d.frames(1);
    let q1 = d.sequence();
    assert_eq!(q1.video_tracks[0].transitions.len(), 2, "the copy carried its own transition");
    let (home, copy_tr) = (q1.video_tracks[0].transitions[0].clone(), q1.video_tracks[0].transitions[1].clone());
    assert_eq!(home.start, tr0.start, "the original's transition stayed");
    assert_ne!(copy_tr.id, tr0.id, "the copy's transition is a fresh one");
    let copy = q1.video_tracks[0].items.iter().find(|i| i.id != a0.id).expect("a new clip appeared");
    assert_eq!(copy_tr.to, Some(copy.id), "the copy's fade sits on the copy");
}

/// A fade rides with its clip even onto another track: the preview draws it on the destination
/// row while dragging (it used to vanish until the drop — its home row skipped it and the
/// destination row never drew it), and the drop puts it there.
#[test]
fn dragging_a_clip_to_another_track_carries_its_fade_in_the_preview() {
    let mut d = harness();
    let q0 = d.sequence();
    // a clip far to the right on V2 marks that track's row
    let v2 = q0.video_tracks[1].id;
    let rate = d.app().session.sequence_rate();
    d.exec("timeline.place", json!({"item":5,"time":rate.tick_of(200).0,"duration":rate.tick_of(24).0,"track": v2.0}));
    d.frames(1);
    let q0 = d.sequence();
    let (a0, tr0) = (q0.video_tracks[0].items[0].clone(), q0.video_tracks[0].transitions[0].clone());
    let a_rect = d.rect(&format!("timeline.clip.{}", a0.id.0));
    let tr_rect = d.rect(&format!("timeline.transition.{}", tr0.id.0));
    let v2_rect = d.rect(&format!("timeline.clip.{}", q0.video_tracks[1].items[0].id.0));
    assert_eq!(tr0.to, Some(a0.id), "the fade-in sits on the dragged clip");
    let gap_before = tr_rect.min.x - a_rect.min.x;
    let y = a_rect.center().y;
    // press clear of the fade band (it covers the left 75 px of the clip) and of the edge zones
    let x0 = a_rect.left() + 110.0;
    d.pointer(pos2(x0, y), Some(true));
    for i in 1..=6 {
        // move into the V2 row first (track crossing), so the pointer ends up there
        let p = pos2(x0 + 20.0 * i as f32, y + (v2_rect.center().y - y) * i as f32 / 6.0);
        d.pointer(p, None);
    }
    // mid-drag: the fade previews where the drop will put it, on the V2 row, still keeping its
    // offset to the clip (a running drag's preview lands on the next frame: updates repaint
    // instead of discarding, so multi-pass frames do not string together)
    d.frames(1);
    let tr_mid = d.rect(&format!("timeline.transition.{}", tr0.id.0));
    let clip_mid = d.rect(&format!("timeline.clip.{}", a0.id.0));
    // a transition's band is inside the destination row, below the row's top and above its bottom
    let v2_row = d.rect(&format!("timeline.clip.{}", q0.video_tracks[1].items[0].id.0));
    assert!(tr_mid.min.y >= v2_row.min.y && tr_mid.max.y <= v2_row.max.y + 1.0, "fade not previewed on the destination row: {tr_mid:?} (row {v2_row:?})");
    let gap_mid = tr_mid.min.x - clip_mid.min.x;
    assert!((gap_mid - gap_before).abs() < 1.0, "fade lagged: gap {gap_before} -> {gap_mid}");
    d.pointer(pos2(x0 + 140.0, v2_rect.center().y), Some(false));
    // the release pass itself draws the committed clip (Commit discards, rerunning this frame):
    // no further move or frame is needed for the final frame to be right
    let clip_done = d.rect(&format!("timeline.clip.{}", a0.id.0));
    assert!(clip_done.min.y >= v2_row.min.y && clip_done.max.y <= v2_row.max.y + 1.0, "the release pass already draws the clip on V2: {clip_done:?}");
    assert!((clip_done.min.x - a_rect.min.x - 140.0).abs() < 4.0, "the release pass already draws the clip at the drop: {clip_done:?} from {a_rect:?}");
    let q1 = d.sequence();
    assert!(q1.video_tracks[0].transitions.is_empty(), "the fade left V1");
    let v2t = q1.video_tracks.iter().find(|t| t.id == v2).unwrap();
    assert!(v2t.items.iter().any(|i| i.id == a0.id), "the clip landed on V2");
    let (a1, tr1) = (v2t.items.iter().find(|i| i.id == a0.id).unwrap(), &v2t.transitions[0]);
    assert_eq!(tr1.start.0 - tr0.start.0, a1.start.0 - a0.start.0, "the committed transition moved with the clip");
}

/// A clip's volume line goes with it while it is dragged, also onto another track (it stayed at the clip's old time).
#[test]
fn a_clip_dragged_to_another_track_takes_its_volume_line_along() {
    let mut d = zoomed(demo_session());
    d.app().ui.timeline.time.points_per_second = 12.0;
    d.frames(2);
    let clip = d.sequence().audio_tracks[0].items[0].id;
    let row = d.rect("timeline.track.A2.locked").center().y;
    let key = format!("timeline.clip.{}", clip.0);
    let (home, line_home) = (d.rect(&key), d.rect(&format!("{key}.volume")));
    let press = home.left_top() + egui::vec2(home.width() / 3.0, 8.0);
    d.pointer(press, None);
    d.pointer(press, Some(true));
    for step in 1..=6 {
        d.pointer(pos2(press.x + 4.0 * step as f32, press.y + (row - press.y) * step as f32 / 6.0), None);
    }
    d.frames(2);
    let (clip_now, line) = (d.rect(&key), d.rect(&format!("{key}.volume")));
    assert!(clip_now.center().y > home.bottom(), "premise: the drag shows the clip on A2");
    assert!(clip_now.left() - home.left() > 10.0, "premise: the drag shows the clip later");
    let lag = (line.left() - clip_now.left()) - (line_home.left() - home.left());
    assert!(lag.abs() < 2.0, "the line {line:?} goes with its clip {clip_now:?}");
}

/// A running value-line drag previews on the frame after the last move, with no further pointer
/// move: updates repaint into the next frame instead of discarding this one, so stopping the
/// pointer still leaves the line drawn at its last level one frame later.
#[test]
fn a_volume_line_drag_previews_without_another_pointer_move() {
    let mut d = zoomed(demo_session());
    let clip = d.sequence().audio_tracks[0].items[0].id;
    let key = format!("timeline.clip.{}.volume", clip.0);
    let line = d.rect(&key);
    let press = line.center();
    d.pointer(press, Some(true));
    for i in 1..=6 {
        d.pointer(pos2(press.x, press.y - 2.0 * i as f32), None);
    }
    // pointer stopped, button still down: the drag update requested a repaint, and that frame shows the line at the pointer
    assert_eq!(
        d.harness.output().viewport_output[&egui::ViewportId::ROOT].repaint_delay,
        std::time::Duration::ZERO,
        "a running value-line drag must request a repaint"
    );
    d.frames(1);
    let moved = d.rect(&key);
    assert!(moved.min.y < line.min.y - 8.0, "the line {line:?} -> {moved:?} did not follow the last move");
    d.pointer(pos2(press.x, press.y - 12.0), Some(false));
}

/// Escape cancels a running clip drag in the pass carrying the Escape (Cancel discards,
/// rerunning that frame): the clip is drawn back home with no further move or frame.
#[test]
fn an_escaped_clip_drag_draws_back_home_in_the_cancel_pass() {
    let mut d = harness();
    let q0 = d.sequence();
    let a0 = q0.video_tracks[0].items[0].clone();
    let key = format!("timeline.clip.{}", a0.id.0);
    let home = d.rect(&key);
    let y = home.center().y;
    let x0 = home.left() + 110.0;
    d.pointer(pos2(x0, y), Some(true));
    for i in 1..=6 {
        d.pointer(pos2(x0 + 10.0 * i as f32, y), None);
    }
    assert_ne!(d.rect(&key), home, "premise: the drag moved the clip before Escape");
    d.harness.input_mut().events.push(Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() });
    d.frames(1);
    assert_eq!(d.rect(&key), home, "the cancel pass already draws the clip back home");
}
