//! Keyboard Shortcuts ▸ Fixed Keys lists what the mouse does on the Timeline. Every listed row is one [`Case`] here,
//! which plays the gesture in the Timeline and checks what the row says; a row without a case fails. The Selection
//! tool's rows about a clip's end or a cut are played again with the trim setting on.
//!
//! These tests take far over a second, one to two minutes together on a busy computer: there are some 80 rows, and each
//! is played in an app of its own, so that no gesture meets what another left behind. The parts run in parallel.

use std::collections::BTreeSet;
use std::sync::Arc;

use crate::support::{Drive, Launch, builder, driver, pointer_drag};
use egui::{Event, Modifiers, PointerButton, Pos2, pos2, vec2};
use filmcraft_engine::Session;
use filmcraft_engine::trim::TrimKind;
use filmcraft_project::{ClipId, TrackItem};
use filmcraft_time::Tick;
use filmcraft_ui_egui::state::Tool;
use serde_json::{Value, json};

driver!(Driver);

/// The time one frame takes, and the frames waited after a press or drag: together longer than a double click may
/// take, so few long frames rather than many short ones.
const STEP: f32 = 0.1;
const PAUSE: usize = 4;
/// How far from a cut a press inside a transition must be to take the transition, not the cut.
const BESIDE_CUT: f32 = 12.0;

/// Where a press lands.
#[derive(Clone, Copy)]
enum At {
    /// A clip's name, clear of its volume line.
    Body(usize),
    /// A clip's Out edge, this far inside it.
    Out(usize, f32),
    /// The middle of the audio clip's volume line.
    Line(usize),
}

/// The linked pairs of the test sequence, by their place on V1 and A1: two that meet at a cut at 8 s, a third after
/// another cut, ending at 24 s.
const A: usize = 0;
const B: usize = 1;
const C: usize = 2;

const NONE: Modifiers = Modifiers::NONE;
const SHIFT: Modifiers = Modifiers::SHIFT;
const ALT: Modifiers = Modifiers::ALT;
/// Cmd on macOS, Ctrl elsewhere.
const CMD: Modifiers =
    if cfg!(target_os = "macos") { Modifiers { mac_cmd: true, command: true, ..NONE } } else { Modifiers { ctrl: true, command: true, ..NONE } };
const CMD_SHIFT: Modifiers = Modifiers { shift: true, ..CMD };

fn mods_json(m: Modifiers) -> Value {
    json!({"alt": m.alt, "shift": m.shift, "command": m.command, "ctrl": m.ctrl})
}

/// A 30 s bars-and-tone clip on V1 and A1, cut at 8 s and 16 s, its last part trimmed to end at 24 s.
fn session() -> Session {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"fps": 25, "video": 2, "audio": 2})).unwrap();
    let bars = s.execute("file.newBarsAndTone", json!({"seconds": 30})).unwrap()["item"].as_u64().unwrap();
    s.execute("timeline.place", json!({"item": bars, "seconds": 0.0, "duration": s.sequence_rate().tick_of(600).0})).unwrap();
    for frame in [200, 400] {
        s.execute("timeline.razor", json!({"time": s.sequence_rate().tick_of(frame).0})).unwrap();
    }
    s.execute("sequence.snap", json!({"on": false})).unwrap();
    s.execute("edit.deselectAll", json!({})).unwrap();
    s
}

impl Driver {
    fn start(tool: &str, session: Session) -> Self {
        let mut d = Self::open(session, builder().with_step_dt(STEP));
        d.ok("ui.set", json!({"tool": tool, "timeline": {"pps": 30.0, "scroll": 0.0}}));
        d.frames(3);
        d
    }

    fn video(&mut self, i: usize) -> TrackItem {
        self.app().session.active_sequence().unwrap().video_tracks[0].items[i].clone()
    }

    fn audio(&mut self, i: usize) -> TrackItem {
        self.app().session.active_sequence().unwrap().audio_tracks[0].items[i].clone()
    }

    fn item(&mut self, id: ClipId) -> TrackItem {
        self.app().session.active_sequence().unwrap().find_item(id).unwrap().1.clone()
    }

    /// The number of clips on each track.
    fn counts(&mut self) -> Vec<usize> {
        self.app().session.active_sequence().unwrap().all_tracks().map(|t| t.items.len()).collect()
    }

    fn selected(&mut self) -> BTreeSet<u64> {
        self.app().session.state.selection.iter().map(|c| c.0).collect()
    }

    fn select(&mut self, clips: &[ClipId]) {
        let ids: Vec<u64> = clips.iter().map(|c| c.0).collect();
        self.exec("timeline.select", json!({"clips": ids}));
        self.frames(2);
    }

    fn rect(&mut self, key: &str) -> egui::Rect {
        crate::support::egui_rect(self.expect_rect(key))
    }

    fn at(&mut self, at: At) -> Pos2 {
        match at {
            At::Body(i) => {
                let id = self.video(i).id.0;
                let r = self.rect(&format!("timeline.clip.{id}"));
                pos2(r.center().x, r.top() + 6.0)
            }
            At::Out(i, inside) => {
                let id = self.video(i).id.0;
                let r = self.rect(&format!("timeline.clip.{id}"));
                pos2(r.right() - inside, r.top() + 6.0)
            }
            At::Line(i) => {
                let id = self.audio(i).id.0;
                self.rect(&format!("timeline.clip.{id}.volume")).center()
            }
        }
    }

    /// A point of empty track above the clip on V1: the V2 row.
    fn above(&mut self, i: usize, dx: f32) -> Pos2 {
        let body = self.at(At::Body(i));
        let row = self.app().tl.rows.iter().filter(|r| r.kind == craft::timeline::TrackKind::Video).map(|r| r.visible).find(|r| r.bottom() < body.y);
        pos2(body.x + dx, row.expect("a video track above V1").center().y)
    }

    fn press_at(&mut self, p: Pos2, mods: Modifiers) {
        self.ok("ui.click", json!({"x": p.x, "y": p.y, "modifiers": mods_json(mods)}));
        // two clicks at one place must not make a double click
        self.frames(PAUSE);
    }

    fn press(&mut self, at: At, mods: Modifiers) {
        let p = self.at(at);
        self.press_at(p, mods);
    }

    fn drag_from(&mut self, from: Pos2, to: Pos2, mods: Modifiers) {
        self.ok("ui.drag", json!({"from": {"x": from.x, "y": from.y}, "to": {"x": to.x, "y": to.y}, "steps": 12, "modifiers": mods_json(mods)}));
        self.frames(PAUSE);
    }

    fn drag(&mut self, at: At, dx: f32, dy: f32, mods: Modifiers) {
        let p = self.at(at);
        self.drag_from(p, p + vec2(dx, dy), mods);
    }

    fn keys_of(&mut self, i: usize) -> Vec<Tick> {
        let clip = self.audio(i);
        clip.effects.iter().filter(|e| e.effect == "volume").filter_map(|e| e.params.get("level")).flat_map(|p| p.keyframes.iter().map(|k| k.time)).collect()
    }

    /// The volume of the audio clip, as saved: its value and keyframes.
    fn level(&mut self, i: usize) -> String {
        let clip = self.audio(i);
        format!("{:?}", clip.effects.iter().find(|e| e.effect == "volume").and_then(|e| e.params.get("level")))
    }

    fn view(&mut self) -> (f64, f64) {
        let v = &self.app().ui.timeline.time;
        (v.start.seconds(), v.points_per_second)
    }

    fn wheel(&mut self, at: Pos2, mods: Modifiers) {
        self.harness.input_mut().events.push(Event::PointerMoved(at));
        self.frames(1);
        self.harness.input_mut().events.push(Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(0.0, -40.0),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Unknown,
            modifiers: mods,
        });
        self.frames(20);
    }
}

fn pair(d: &mut Driver, i: usize) -> BTreeSet<u64> {
    [d.video(i).id.0, d.audio(i).id.0].into()
}

fn pairs(d: &mut Driver, which: &[usize]) -> BTreeSet<u64> {
    which.iter().flat_map(|&i| pair(d, i)).collect()
}

fn click_selects(d: &mut Driver) {
    d.press(At::Body(A), NONE);
    assert_eq!(d.selected(), pair(d, A));
    d.press(At::Body(B), NONE);
    assert_eq!(d.selected(), pair(d, B));
}

fn click_toggles(d: &mut Driver, mods: Modifiers, linked: bool) {
    d.press(At::Body(A), NONE);
    let other = if linked { pair(d, B) } else { [d.video(B).id.0].into() };
    d.press(At::Body(B), mods);
    assert_eq!(d.selected(), &pair(d, A) | &other);
    d.press(At::Body(B), mods);
    assert_eq!(d.selected(), pair(d, A));
}

fn click_selects_alone(d: &mut Driver) {
    d.press(At::Body(A), NONE);
    d.press(At::Body(B), ALT);
    assert_eq!(d.selected(), [d.video(B).id.0].into());
}

fn drag_moves(d: &mut Driver) {
    let (v, a, counts) = (d.video(C), d.audio(C), d.counts());
    d.drag(At::Body(C), 90.0, 0.0, NONE);
    assert!(d.item(v.id).start > v.start);
    assert_eq!(d.item(a.id).start, d.item(v.id).start);
    assert_eq!(d.counts(), counts);
}

fn drag_keeps_time(d: &mut Driver) {
    let v = d.video(C);
    let from = d.at(At::Body(C));
    let to = d.above(C, 90.0);
    d.drag_from(from, to, SHIFT);
    let seq = d.app().session.active_sequence().unwrap();
    let (track, moved) = seq.find_item(v.id).unwrap();
    assert_eq!((track, moved.start), (seq.video_tracks[1].id, v.start));
}

fn drag_copies(d: &mut Driver) {
    let (v, counts) = (d.video(C), d.counts().iter().sum::<usize>());
    d.drag(At::Body(C), 260.0, 0.0, ALT);
    assert_eq!(d.item(v.id).start, v.start);
    assert_eq!(d.counts().iter().sum::<usize>(), counts + 2);
}

fn drag_inserts(d: &mut Driver) {
    let total = |d: &mut Driver| d.app().session.active_sequence().unwrap().video_tracks[0].items.iter().map(|i| i.duration.0).sum::<i64>();
    let (v, before) = (d.video(C), total(d));
    // onto the middle of the first clip: an overwrite would lose some of it, an insert loses nothing
    let from = d.at(At::Body(C));
    let to = d.at(At::Body(A));
    d.drag_from(from, to, CMD);
    assert!(d.item(v.id).start < v.start);
    assert_eq!(total(d), before);
}

fn edit_points(d: &mut Driver) -> Vec<TrimKind> {
    d.app().session.state.edit_points.iter().map(|e| e.kind).collect()
}

fn end_click_selects(d: &mut Driver, at: At, mods: Modifiers, kind: TrimKind) {
    d.press(at, mods);
    let points = edit_points(d);
    assert!(!points.is_empty() && points.iter().all(|k| *k == kind), "{points:?}");
}

fn end_click_adds(d: &mut Driver) {
    d.press(At::Out(C, 2.0), NONE);
    let first = edit_points(d).len();
    d.press(At::Out(A, 2.0), SHIFT);
    assert!(edit_points(d).len() > first);
}

/// A drag of the Out edge of the first clip to the left: the clip shortens, and `kind` says what the next one does.
fn end_drag(d: &mut Driver, inside: f32, mods: Modifiers, kind: TrimKind) {
    d.app().ui.status.clear();
    let (a, b, audio) = (d.video(A), d.video(B), d.audio(A));
    d.drag(At::Out(A, inside), -60.0, 0.0, mods);
    let (a2, b2) = (d.item(a.id), d.item(b.id));
    let cut = a2.duration - a.duration;
    assert!(cut < Tick::ZERO, "no trim: {:?}", d.app().ui.status);
    let linked = d.item(audio.id).duration;
    assert_eq!(linked == a2.duration, !mods.alt, "the linked sound");
    match kind {
        TrimKind::Trim => assert_eq!((b2.start, b2.duration), (b.start, b.duration)),
        TrimKind::Ripple => assert_eq!((b2.start - b.start, b2.duration), (cut, b.duration)),
        TrimKind::Roll => assert_eq!((b2.start - b.start, b2.duration - b.duration), (cut, -cut)),
    }
}

fn line_drag(d: &mut Driver) {
    let before = d.level(A);
    d.drag(At::Line(A), 0.0, 12.0, NONE);
    assert_ne!(d.level(A), before);
}

fn line_click_adds(d: &mut Driver, mods: Modifiers) {
    d.press(At::Line(A), mods);
    assert_eq!(d.keys_of(A).len(), 1);
}

fn key_drag(d: &mut Driver, add: Modifiers) {
    d.press(At::Line(A), add);
    let before = d.keys_of(A);
    let id = d.audio(A).id.0;
    let key = d.rect(&format!("timeline.clip.{id}.volume.kf.0")).center();
    d.drag_from(key, key + vec2(45.0, 0.0), NONE);
    let after = d.keys_of(A);
    assert_eq!(after.len(), 1);
    assert_ne!(after, before);
}

fn shift_drag_changes_all(d: &mut Driver) {
    let (a, b) = (d.audio(A).id, d.audio(B).id);
    d.select(&[a, b]);
    let other = d.level(B);
    d.drag(At::Line(A), 0.0, 12.0, SHIFT);
    assert_ne!(d.level(B), other);
    // and the same by a keyframe of one of them
    let add = if d.app().ui.tool == Tool::Pen { NONE } else { CMD };
    d.press(At::Line(A), add);
    d.select(&[a, b]);
    let other = d.level(B);
    let key = d.rect(&format!("timeline.clip.{}.volume.kf.0", a.0)).center();
    d.drag_from(key, key + vec2(0.0, 8.0), SHIFT);
    assert_ne!(d.level(B), other);
}

/// Cross dissolves at both ends of the middle clip.
fn transitions(d: &mut Driver) -> Vec<u64> {
    let b = d.video(B).id.0;
    for edge in ["in", "out"] {
        d.exec("sequence.applyVideoTransition", json!({"clip": b, "edge": edge, "frames": 50}));
    }
    d.frames(3);
    d.app().session.active_sequence().unwrap().video_tracks[0].transitions.iter().map(|t| t.id.0).collect()
}

fn selected_transitions(d: &mut Driver) -> usize {
    d.app().session.state.transition_selection.len()
}

fn click_transition(d: &mut Driver, id: u64, mods: Modifiers) {
    let p = d.rect(&format!("timeline.transition.{id}")).center();
    d.press_at(p, mods);
}

fn transition_click(d: &mut Driver) {
    let ids = transitions(d);
    d.exec("edit.deselectAll", json!({}));
    click_transition(d, ids[0], NONE);
    assert_eq!(selected_transitions(d), 1);
}

fn transition_toggle(d: &mut Driver, mods: Modifiers) {
    let ids = transitions(d);
    d.exec("edit.deselectAll", json!({}));
    click_transition(d, ids[0], NONE);
    click_transition(d, ids[1], mods);
    assert_eq!(selected_transitions(d), 2);
    click_transition(d, ids[1], mods);
    assert_eq!(selected_transitions(d), 1);
}

/// Where each clip on V1 and A1 lies.
fn placed(d: &mut Driver) -> Vec<(Tick, Tick)> {
    let seq = d.app().session.active_sequence().unwrap();
    [&seq.video_tracks[0], &seq.audio_tracks[0]].iter().flat_map(|t| t.items.iter().map(|i| (i.start, i.duration))).collect()
}

fn span(d: &mut Driver, id: u64) -> (Tick, Tick) {
    let t = d.app().session.active_sequence().unwrap().video_tracks[0].transitions.iter().find(|t| t.id.0 == id).unwrap().clone();
    (t.start, t.duration)
}

fn drag_transition(d: &mut Driver, id: u64, from: fn(egui::Rect) -> Pos2) {
    let p = from(d.rect(&format!("timeline.transition.{id}")));
    d.drag_from(p, p + vec2(15.0, 0.0), NONE);
}

/// A point of a transition beside its cut, which is the middle of a centred one.
fn beside_cut(r: egui::Rect) -> Pos2 {
    r.center() + vec2(BESIDE_CUT, 0.0)
}

fn transition_drag(d: &mut Driver) {
    let ids = transitions(d);
    let (before, clips) = (span(d, ids[0]), placed(d));
    drag_transition(d, ids[0], beside_cut);
    let moved = span(d, ids[0]);
    assert!(moved.0 != before.0 && moved.1 == before.1, "moved: {before:?} {moved:?}");
    drag_transition(d, ids[0], |r| pos2(r.right() - 2.0, r.center().y));
    assert!(span(d, ids[0]).1 > moved.1, "resized");
    assert_eq!(placed(d), clips, "the clips stay");
}

/// A fade with nothing after it: a drag on its middle moves its end over the clip, not the whole fade.
fn fade_drag(d: &mut Driver) {
    let c = d.video(C).id.0;
    d.exec("sequence.applyVideoTransition", json!({"clip": c, "edge": "out", "frames": 50}));
    d.frames(3);
    let fade = d.app().session.active_sequence().unwrap().video_tracks[0].transitions[0].id.0;
    let (before, clips) = (span(d, fade), placed(d));
    drag_transition(d, fade, |r| r.center());
    let now = span(d, fade);
    assert!(now.1 < before.1, "resized: {before:?} {now:?}");
    assert_eq!(now.0 + now.1, before.0 + before.1, "the end at the clip's edge stays");
    assert_eq!(placed(d), clips, "the clips stay");
}

fn transition_cut_drag(d: &mut Driver) {
    let id = transitions(d)[0];
    let (a, b, audio, before) = (d.video(A), d.video(B), d.audio(A), span(d, id));
    drag_transition(d, id, |r| r.center());
    let (a2, b2) = (d.item(a.id), d.item(b.id));
    let cut = a2.duration - a.duration;
    assert!(cut > Tick::ZERO, "no roll: {:?}", d.app().ui.status);
    assert_eq!((b2.start - b.start, b2.duration - b.duration), (cut, -cut));
    assert_eq!(d.item(audio.id).duration, a2.duration, "the linked sound");
    assert_eq!(span(d, id).1, before.1);
}

fn gap_click(d: &mut Driver) {
    let (a, b, c) = (d.video(A), d.video(B), d.video(C));
    let lift = |d: &mut Driver, clip: ClipId| {
        d.select(&[clip]);
        d.exec("edit.clear", json!({}));
        d.frames(3);
    };
    lift(d, b.id);
    let left = d.rect(&format!("timeline.clip.{}", a.id.0)).right();
    let right = d.rect(&format!("timeline.clip.{}", c.id.0)).left();
    let p = pos2((left + right) / 2.0, d.at(At::Body(A)).y);
    let gap = |d: &mut Driver| d.app().session.state.gap_selection.map(|g| (g.track, g.range.start, g.range.end()));
    let track = d.app().session.active_sequence().unwrap().video_tracks[0].id;
    d.press(At::Body(A), NONE);
    d.press_at(p, NONE);
    assert_eq!(gap(d), Some((track, a.start + a.duration, c.start)), "between clips");
    assert!(d.selected().is_empty());
    lift(d, a.id);
    d.press_at(p, NONE);
    assert_eq!(gap(d), Some((track, Tick::ZERO, c.start)), "before the first clip");
}

fn empty_click(d: &mut Driver) {
    d.press(At::Body(A), NONE);
    let p = d.above(A, 0.0);
    d.press_at(p, NONE);
    assert!(d.selected().is_empty());
}

/// A box from the empty track above, down over the names of the clips `from` to `to`.
fn sweep(d: &mut Driver, over: usize, mods: Modifiers) {
    let start = d.above(over, -30.0);
    let body = d.at(At::Body(over));
    d.drag_from(start, body + vec2(30.0, 0.0), mods);
}

fn box_selects(d: &mut Driver) {
    d.press(At::Body(C), NONE);
    sweep(d, A, NONE);
    assert_eq!(d.selected(), pair(d, A));
}

fn box_adds(d: &mut Driver) {
    d.press(At::Body(C), NONE);
    sweep(d, A, SHIFT);
    assert_eq!(d.selected(), pairs(d, &[A, C]));
}

fn box_toggles(d: &mut Driver) {
    d.press(At::Body(C), NONE);
    sweep(d, A, CMD);
    assert_eq!(d.selected(), pairs(d, &[A, C]));
    // over the picture alone, the linked sound brings the picture back
    sweep(d, A, CMD);
    assert_eq!(d.selected(), pairs(d, &[A, C]));
    let from = d.above(A, -30.0);
    let line = d.at(At::Line(A));
    d.drag_from(from, line + vec2(30.0, 0.0), CMD);
    assert_eq!(d.selected(), pair(d, C));
}

fn box_leaves_links(d: &mut Driver) {
    sweep(d, A, ALT);
    assert_eq!(d.selected(), [d.video(A).id.0].into());
}

/// The three gestures the Ripple, Rolling and Rate Stretch tools share with the Selection tool.
fn as_selection(d: &mut Driver) {
    click_toggles(d, SHIFT, true);
    d.exec("edit.deselectAll", json!({}));
    box_selects(d);
    drag_copies(d);
}

fn speed_drag(d: &mut Driver, mods: Modifiers) {
    let (v, a) = (d.video(C), d.audio(C));
    d.drag(At::Out(C, 2.0), -60.0, 0.0, mods);
    assert!(d.item(v.id).speed > v.speed);
    assert_eq!(d.item(a.id).speed > a.speed, !mods.alt, "the linked sound");
}

fn slip(d: &mut Driver) {
    let b = d.video(B);
    d.drag(At::Body(B), -45.0, 0.0, NONE);
    let now = d.item(b.id);
    assert_ne!(now.source_in, b.source_in);
    assert_eq!((now.start, now.duration), (b.start, b.duration));
}

fn slide(d: &mut Driver) {
    let (a, b) = (d.video(A), d.video(B));
    d.drag(At::Body(B), 45.0, 0.0, NONE);
    let now = d.item(b.id);
    assert!(now.start > b.start);
    assert_eq!((now.source_in, now.duration), (b.source_in, b.duration));
    assert!(d.item(a.id).duration > a.duration);
}

fn razor(d: &mut Driver, mods: Modifiers) {
    // a clip on V2 over the first one, linked to nothing
    let bars = d.video(A).item.0;
    let ten = d.app().session.sequence_rate().tick_of(250).0;
    d.exec("timeline.place", json!({"item": bars, "seconds": 0.0, "duration": ten, "track": "V2", "audio": false}));
    d.frames(3);
    let before = d.counts();
    d.press(At::Body(A), mods);
    let after = d.counts();
    assert_eq!(after[0], before[0] + 1, "the clicked clip");
    assert_eq!(after[1] > before[1], mods.shift, "the other track");
}

fn hand(d: &mut Driver) {
    d.ok("ui.set", json!({"timeline": {"pps": 120.0, "scroll": 4.0}}));
    d.frames(3);
    let before = d.view();
    let p = d.at(At::Body(B));
    d.drag_from(p, p + vec2(-200.0, 0.0), NONE);
    assert!(d.view().0 > before.0);
}

fn zoom(d: &mut Driver, mods: Modifiers) {
    let before = d.view().1;
    let p = d.at(At::Body(B));
    d.press_at(p, mods);
    let after = d.view().1;
    assert!(if mods.alt { after < before } else { after > before }, "{before} -> {after}");
}

/// The pairs a click on the middle clip with a Track Select tool picks.
fn picks(d: &mut Driver, backward: bool) -> BTreeSet<u64> {
    pairs(d, if backward { &[A, B] } else { &[B, C] })
}

fn track_select(d: &mut Driver, backward: bool) {
    d.press(At::Body(B), NONE);
    assert_eq!(d.selected(), picks(d, backward));
}

fn track_select_one(d: &mut Driver, backward: bool) {
    // a clip on V2 over the middle one, linked to nothing, which a click on every track would pick
    let bars = d.video(A).item.0;
    let ten = d.app().session.sequence_rate().tick_of(100).0;
    d.exec("timeline.place", json!({"item": bars, "seconds": 10.0, "duration": ten, "track": "V2", "audio": false}));
    d.frames(3);
    d.press(At::Body(B), NONE);
    assert!(d.selected().len() > picks(d, backward).len());
    d.press(At::Body(B), SHIFT);
    // the clicked track's clips and what is linked to them
    assert_eq!(d.selected(), picks(d, backward));
}

fn track_select_drag(d: &mut Driver, backward: bool, mods: Modifiers) {
    let (moved, stays) = if backward { (A, C) } else { (C, A) };
    let (v, still) = (d.video(moved), d.video(stays));
    let total = d.counts().iter().sum::<usize>();
    // to the V2 row, so that nothing lies where the clips land
    let from = d.at(At::Body(B));
    let to = d.above(B, if backward { 0.0 } else { 90.0 });
    d.drag_from(from, to, mods);
    assert_eq!(d.item(still.id).start, still.start);
    let seq = d.app().session.active_sequence().unwrap();
    let now = seq.find_item(v.id).map(|(t, i)| (t, i.start));
    if mods.alt {
        assert_eq!(now, Some((seq.video_tracks[0].id, v.start)), "the original stays");
        assert_eq!(d.counts().iter().sum::<usize>(), total + 4);
    } else {
        assert_eq!(now.map(|n| n.0), Some(seq.video_tracks[1].id), "moved");
        assert_eq!(d.counts().iter().sum::<usize>(), total);
    }
}

fn track_select_insert(d: &mut Driver, backward: bool) {
    let total = |d: &mut Driver| d.app().session.active_sequence().unwrap().video_tracks[0].items.iter().map(|i| i.duration.0).sum::<i64>();
    let before = total(d);
    let first = d.video(if backward { A } else { B });
    let from = d.at(At::Body(B));
    let to = from + vec2(if backward { 360.0 } else { -120.0 }, 0.0);
    d.drag_from(from, to, CMD);
    assert_ne!(d.item(first.id).start, first.start);
    assert_eq!(total(d), before, "nothing was overwritten");
}

fn middle_drag(d: &mut Driver) {
    d.ok("ui.set", json!({"timeline": {"pps": 120.0, "scroll": 4.0}}));
    d.frames(3);
    let before = d.view();
    let from = d.at(At::Body(B));
    let to = from + vec2(-200.0, 0.0);
    let button = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Middle, pressed, modifiers: NONE };
    for event in [Event::PointerMoved(from), button(from, true), Event::PointerMoved(from + vec2(-100.0, 0.0)), Event::PointerMoved(to), button(to, false)] {
        d.harness.input_mut().events.push(event);
        d.frames(1);
    }
    d.frames(3);
    assert!(d.view().0 > before.0);
}

#[derive(Debug, PartialEq)]
enum Turn {
    Time,
    Tracks,
    Zoom,
}

/// What one turn of the wheel over the tracks, or the ruler, did.
fn turn(d: &mut Driver, over: &str, mods: Modifiers, horizontal: bool) -> Turn {
    d.app().session.prefs.timeline.mouse_scrolling = if horizontal { "horizontal" } else { "vertical" }.into();
    d.ok("ui.set", json!({"timeline": {"pps": 120.0, "scroll": 4.0}}));
    // tall tracks, so that there is something to scroll up and down
    d.app().ui.timeline.video_track_h = 250.0;
    d.app().ui.timeline.v_scroll = 100.0;
    d.frames(5);
    let (before, tracks) = (d.view(), d.app().ui.timeline.v_scroll);
    let p = d.rect(over).center();
    d.wheel(p, mods);
    let after = d.view();
    if after.1 != before.1 {
        Turn::Zoom
    } else if after.0 != before.0 {
        Turn::Time
    } else {
        assert_ne!(d.app().ui.timeline.v_scroll, tracks, "the wheel did nothing");
        Turn::Tracks
    }
}

fn wheel_tracks(d: &mut Driver, mods: Modifiers, horizontal: bool, expected: Turn) {
    // over V1: the video pane, whose tracks are taller than it
    let first = format!("timeline.clip.{}", d.video(A).id.0);
    assert_eq!(turn(d, &first, mods, horizontal), expected);
}

fn header_wheel(d: &mut Driver) {
    let height = |d: &mut Driver| (d.app().ui.timeline.video_track_h, d.app().ui.timeline.audio_track_h);
    let before = height(d);
    let p = d.rect("timeline.track.V1.target").center();
    d.wheel(p, SHIFT);
    let after = height(d);
    assert!(after.0 != before.0 && after.1 == before.1);
}

/// A Timeline setting that changes what rows say.
#[derive(Clone, Copy, PartialEq)]
enum Setting {
    Default,
    TrimsWithoutKeys,
    HorizontalWheel,
}

struct Case {
    group: &'static str,
    gesture: &'static str,
    keys: &'static str,
    tool: &'static str,
    setting: Setting,
    play: fn(&mut Driver),
}

/// The held keys as the dialog writes them on this system.
fn held(keys: &str) -> String {
    let mac = cfg!(target_os = "macos");
    match keys {
        "none" => "No keys".into(),
        "same" => "Same keys".into(),
        "shift" => if mac { "⇧" } else { "Shift" }.into(),
        "alt" => if mac { "⌥" } else { "Alt" }.into(),
        "cmd" => if mac { "⌘" } else { "Ctrl" }.into(),
        "cmd+shift" => if mac { "⇧⌘" } else { "Ctrl+Shift" }.into(),
        other => panic!("unknown keys {other}"),
    }
}

#[rustfmt::skip]
fn cases() -> Vec<Case> {
    use Setting::{Default as D, HorizontalWheel as H, TrimsWithoutKeys as T};
    let mut all = Vec::new();
    macro_rules! case {
        ($group:literal, $tool:literal, $setting:expr, $keys:literal, $gesture:literal, $play:expr) => {
            all.push(Case { group: $group, gesture: $gesture, keys: $keys, tool: $tool, setting: $setting, play: $play })
        };
    }
    macro_rules! sel { ($keys:literal, $gesture:literal, $play:expr) => { case!("Selection tool", "Selection", D, $keys, $gesture, $play) }; }
    sel!("none", "Click a clip to select it", click_selects);
    sel!("shift", "Click a clip to add it to the selection or remove it", |d| click_toggles(d, SHIFT, true));
    sel!("cmd", "Click a clip to add or remove it without its linked clips", |d| click_toggles(d, CMD, false));
    sel!("alt", "Click a clip to select it without its linked clips", click_selects_alone);
    sel!("none", "Drag a clip to move it", drag_moves);
    sel!("shift", "Drag a clip to another track, keeping its time", drag_keeps_time);
    sel!("alt", "Drag a clip to copy it", drag_copies);
    sel!("cmd", "Drag a clip to insert it", drag_inserts);
    sel!("none", "Click a clip's end to select the edit point", |d| end_click_selects(d, At::Out(C, 2.0), NONE, TrimKind::Trim));
    sel!("none", "Drag a clip's end to trim it", |d| end_drag(d, 2.0, NONE, TrimKind::Trim));
    case!("Selection tool", "Selection", T, "none", "Click a clip's end to select its Ripple or Roll edit point", |d| {
        end_click_selects(d, At::Out(C, 5.0), NONE, TrimKind::Ripple);
        end_click_selects(d, At::Out(A, 1.0), NONE, TrimKind::Roll);
    });
    case!("Selection tool", "Selection", T, "none", "Drag a clip's end to ripple trim it", |d| end_drag(d, 5.0, NONE, TrimKind::Ripple));
    case!("Selection tool", "Selection", T, "none", "Drag a cut to roll it", |d| end_drag(d, 1.0, NONE, TrimKind::Roll));
    sel!("shift", "Click a clip's end to add an edit point", end_click_adds);
    sel!("cmd", "Click a clip's end to select its Ripple edit point", |d| end_click_selects(d, At::Out(C, 2.0), CMD, TrimKind::Ripple));
    sel!("cmd+shift", "Click a cut to select its Roll edit point", |d| end_click_selects(d, At::Out(A, 2.0), CMD_SHIFT, TrimKind::Roll));
    sel!("cmd", "Drag a clip's end to ripple trim it", |d| end_drag(d, 2.0, CMD, TrimKind::Ripple));
    sel!("cmd+shift", "Drag a cut to roll it", |d| end_drag(d, 2.0, CMD_SHIFT, TrimKind::Roll));
    sel!("alt", "Drag a clip's end to trim it without its linked clips", |d| end_drag(d, 2.0, ALT, TrimKind::Trim));
    sel!("none", "Drag a volume line to change its level", line_drag);
    sel!("cmd", "Click a clip's volume line to add a keyframe", |d| line_click_adds(d, CMD));
    sel!("alt", "Click a clip's volume line to add a keyframe", |d| line_click_adds(d, ALT));
    sel!("none", "Drag a volume keyframe to move it", |d| key_drag(d, CMD));
    sel!("shift", "Drag the volume line or a keyframe of a selected clip to change all selected clips", shift_drag_changes_all);
    sel!("none", "Click a transition to select it", transition_click);
    sel!("shift", "Click a transition to add it to the selection or remove it", |d| transition_toggle(d, SHIFT));
    sel!("cmd", "Click a transition to add it to the selection or remove it", |d| transition_toggle(d, CMD));
    sel!("none", "Drag a transition beside its cut to move it, or its end to resize it", transition_drag);
    sel!("none", "Drag a transition that has no clip on one side of it to resize it", fade_drag);
    sel!("none", "Drag the cut inside a transition to roll it", transition_cut_drag);
    sel!("none", "Click a gap before or between clips to select it", gap_click);
    sel!("none", "Click empty space to deselect", empty_click);
    sel!("none", "Drag from empty space to select with a box", box_selects);
    sel!("shift", "Drag from empty space to add to the selection with a box", box_adds);
    sel!("cmd", "Drag from empty space to add or remove with a box; a linked pair leaves only if the box covers both", box_toggles);
    sel!("alt", "Drag from empty space to select with a box, without linked clips", box_leaves_links);

    macro_rules! tool {
        ($group:literal, $tool:literal, $keys:literal, $gesture:literal, $play:expr) => { case!($group, $tool, D, $keys, $gesture, $play) };
    }
    tool!("Ripple Edit tool", "Ripple", "same", "Click or drag a clip, or drag from empty space, as with the Selection tool", as_selection);
    tool!("Ripple Edit tool", "Ripple", "none", "Click a clip's end to select its Ripple edit point", |d| end_click_selects(d, At::Out(C, 2.0), NONE, TrimKind::Ripple));
    tool!("Ripple Edit tool", "Ripple", "shift", "Click a clip's end to add an edit point", end_click_adds);
    tool!("Ripple Edit tool", "Ripple", "none", "Drag a clip's end to ripple trim it", |d| end_drag(d, 2.0, NONE, TrimKind::Ripple));
    tool!("Rolling Edit tool", "Rolling", "same", "Click or drag a clip, or drag from empty space, as with the Selection tool", as_selection);
    tool!("Rolling Edit tool", "Rolling", "none", "Click a cut to select its Roll edit point", |d| end_click_selects(d, At::Out(A, 2.0), NONE, TrimKind::Roll));
    tool!("Rolling Edit tool", "Rolling", "none", "Drag a cut to roll it", |d| end_drag(d, 2.0, NONE, TrimKind::Roll));
    tool!("Rate Stretch tool", "RateStretch", "same", "Click or drag a clip, or drag from empty space, as with the Selection tool", as_selection);
    tool!("Rate Stretch tool", "RateStretch", "none", "Drag a clip's end to change its speed", |d| speed_drag(d, NONE));
    tool!("Rate Stretch tool", "RateStretch", "alt", "Drag a clip's end to change its speed without its linked clips", |d| speed_drag(d, ALT));
    // played on music of its own, see `remix`
    tool!("Remix tool", "Remix", "none", "Drag a music clip's right end to remix it to that length", |_| remix());
    tool!("Slip tool", "Slip", "none", "Drag a clip to slip what it shows", slip);
    tool!("Slide tool", "Slide", "none", "Drag a clip to slide it between its neighbours", slide);
    tool!("Razor tool", "Razor", "none", "Click a clip to split it", |d| razor(d, NONE));
    tool!("Razor tool", "Razor", "shift", "Click a clip to split every track there", |d| razor(d, SHIFT));
    tool!("Pen tool", "Pen", "none", "Click a volume line to add a keyframe", |d| line_click_adds(d, NONE));
    tool!("Pen tool", "Pen", "none", "Drag a volume line to change its level", line_drag);
    tool!("Pen tool", "Pen", "none", "Drag a volume keyframe to move it", |d| key_drag(d, NONE));
    tool!("Pen tool", "Pen", "shift", "Drag the volume line or a keyframe of a selected clip to change all selected clips", shift_drag_changes_all);
    tool!("Hand tool", "Hand", "none", "Drag to pan the Timeline", hand);
    tool!("Zoom tool", "Zoom", "none", "Click to zoom in", |d| zoom(d, NONE));
    tool!("Zoom tool", "Zoom", "alt", "Click to zoom out", |d| zoom(d, ALT));

    tool!("Track Select Forward tool", "TrackSelectForward", "none", "Click to select everything from there to the end", |d| track_select(d, false));
    tool!("Track Select Forward tool", "TrackSelectForward", "shift", "Click to do so on that track only, with the clips linked to them", |d| track_select_one(d, false));
    tool!("Track Select Forward tool", "TrackSelectForward", "none", "Drag to move the clips it selects", |d| track_select_drag(d, false, NONE));
    tool!("Track Select Forward tool", "TrackSelectForward", "alt", "Drag to copy the clips it selects", |d| track_select_drag(d, false, ALT));
    tool!("Track Select Forward tool", "TrackSelectForward", "cmd", "Drag to insert the clips it selects", |d| track_select_insert(d, false));
    tool!("Track Select Backward tool", "TrackSelectBackward", "none", "Click to select everything from the start to there", |d| track_select(d, true));
    tool!("Track Select Backward tool", "TrackSelectBackward", "shift", "Click to do so on that track only, with the clips linked to them", |d| track_select_one(d, true));
    tool!("Track Select Backward tool", "TrackSelectBackward", "none", "Drag to move the clips it selects", |d| track_select_drag(d, true, NONE));
    tool!("Track Select Backward tool", "TrackSelectBackward", "alt", "Drag to copy the clips it selects", |d| track_select_drag(d, true, ALT));
    tool!("Track Select Backward tool", "TrackSelectBackward", "cmd", "Drag to insert the clips it selects", |d| track_select_insert(d, true));

    macro_rules! every {
        ($setting:expr, $keys:literal, $gesture:literal, $play:expr) => { case!("Every tool", "Selection", $setting, $keys, $gesture, $play) };
    }
    every!(D, "none", "Drag with the middle button to pan the Timeline", middle_drag);
    every!(D, "none", "Turn the wheel to scroll the tracks", |d| wheel_tracks(d, NONE, false, Turn::Tracks));
    every!(D, "shift", "Turn the wheel to scroll in time", |d| wheel_tracks(d, SHIFT, false, Turn::Time));
    every!(D, "cmd", "Turn the wheel to scroll in time", |d| wheel_tracks(d, CMD, false, Turn::Time));
    every!(H, "none", "Turn the wheel to scroll in time", |d| wheel_tracks(d, NONE, true, Turn::Time));
    every!(H, "shift", "Turn the wheel to scroll in time", |d| wheel_tracks(d, SHIFT, true, Turn::Time));
    every!(H, "cmd", "Turn the wheel to scroll the tracks", |d| wheel_tracks(d, CMD, true, Turn::Tracks));
    every!(D, "alt", "Turn the wheel to zoom", |d| assert_eq!(turn(d, "timeline.tracks", ALT, false), Turn::Zoom));
    every!(D, "none", "Turn the wheel over the time ruler to zoom", |d| assert_eq!(turn(d, "timeline.ruler", NONE, false), Turn::Zoom));
    every!(D, "shift", "Turn the wheel over a track header to resize the tracks of its kind", header_wheel);
    all
}

/// The Remix tool on 32 s of generated 120 BPM music.
fn remix() {
    const SR: u32 = 48_000;
    let (m, _) = filmcraft_audio_dsp::remix::test_music(SR, 120.0, 16, 5);
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"audio": 1, "video": 1})).unwrap();
    let samples: Vec<f32> = (0..m[0].len()).flat_map(|i| [m[0][i], m[1][i]]).collect();
    let bytes: Arc<[u8]> = filmcraft_engine::previews::write_wav_f32(&samples, SR).into();
    let item = filmcraft_engine::commands::import_bytes(&mut s, "/music.wav", bytes, None).unwrap();
    let placed = s.execute("timeline.place", json!({"item": item.0, "audioTrack": "A1", "seconds": 0.0})).unwrap();
    let clip = ClipId(placed["clips"][0].as_u64().unwrap());
    let mut d = Driver::start("Remix", s);
    // the whole clip in view, so that its end is on screen
    d.ok("ui.set", json!({"timeline": {"pps": 15.0, "scroll": 0.0}}));
    d.frames(3);
    let before = d.item(clip).duration;
    let r = d.rect(&format!("timeline.clip.{}", clip.0));
    let from = pos2(r.right() - 2.0, r.top() + 6.0);
    pointer_drag(&mut d, from, from - vec2(r.width() / 3.0, 0.0), 200);
    d.frames(4);
    assert!(d.item(clip).duration < before, "no remix: {:?}", d.app().ui.status);
}

fn session_for(setting: Setting) -> Session {
    let mut s = session();
    s.prefs.trim.selection_tool_roll_ripple = setting == Setting::TrimsWithoutKeys;
    s.prefs.timeline.mouse_scrolling = if setting == Setting::HorizontalWheel { "horizontal" } else { "vertical" }.into();
    s
}

/// The open Keyboard Shortcuts dialog, on a window tall enough for every Fixed Keys row.
fn open_dialog(session: Session) -> Driver {
    let mut d = Driver::open(session, builder().with_size(vec2(1600.0, 4000.0)));
    // the dialog's language names need fonts the test build does not have
    crate::support::allow_host_error_text(&d.harness.ctx);
    d.ok("ui.menu.invoke", json!({"id": "help.shortcuts"}));
    d.frames(4);
    d
}

fn show_fixed_keys(d: &mut Driver) {
    d.click("shortcuts.context");
    d.click_settle("shortcuts.context.fixed", 6);
}

/// All the rows the open dialog shows under Fixed Keys, as a screen reader reads them: each group's name, then its rows.
/// They come from the table itself, not from the cases, so a new group or key cannot go unnoticed.
fn rows_shown(d: &Driver) -> Vec<(String, String)> {
    use egui::accesskit::Role;
    use egui_kittest::kittest::NodeT;
    // the tree does not keep headers and rows in one order: read them from top to bottom
    let mut nodes: Vec<(f64, Role, String)> = d
        .harness
        .root()
        .children_recursive()
        .filter(|node| std::iter::successors(node.accesskit_node().parent(), |n| n.parent()).any(|n| n.role() == Role::Table))
        .filter_map(|node| {
            let node = node.accesskit_node();
            matches!(node.role(), Role::Heading | Role::Row).then_some(())?;
            Some((node.bounding_box()?.y0, node.role(), node.label()?))
        })
        .collect();
    nodes.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut group = String::new();
    let mut rows = Vec::new();
    for (_, role, label) in nodes {
        if role == Role::Heading {
            group = label;
        } else {
            rows.push((group.clone(), label));
        }
    }
    rows
}

fn listed(setting: Setting) -> Vec<(String, String)> {
    let mut d = open_dialog(session_for(setting));
    show_fixed_keys(&mut d);
    rows_shown(&d)
}

/// Whether the dialog lists the row of `c` under `setting`. A setting replaces rows: with Trims' own on, the Selection
/// tool's rows for a clip's end with no key and with Alt/Option; with the horizontal wheel, the plain wheel rows.
fn listed_under(c: &Case, setting: Setting) -> bool {
    let own = c.setting == setting;
    let replaced = match setting {
        Setting::Default => false,
        Setting::TrimsWithoutKeys => c.group == "Selection tool" && matches!(c.keys, "none" | "alt") && c.gesture.contains("a clip's end"),
        Setting::HorizontalWheel => c.group == "Every tool" && c.gesture.starts_with("Turn the wheel to scroll"),
    };
    own || (c.setting == Setting::Default && !replaced)
}

/// Every row the dialog lists, under each setting that changes rows, is a case below, and every case is listed.
#[test]
fn the_dialog_lists_the_rows_the_cases_play() {
    for setting in [Setting::Default, Setting::TrimsWithoutKeys, Setting::HorizontalWheel] {
        let mut expected: Vec<(String, String)> =
            cases().iter().filter(|c| listed_under(c, setting)).map(|c| (c.group.to_owned(), format!("{}: {}", c.gesture, held(c.keys)))).collect();
        let mut rows = listed(setting);
        expected.sort();
        rows.sort();
        assert_eq!(rows, expected);
    }
}

/// A setting changed while the dialog is open (over the control channel) changes the rows it shows, and keeps the keys
/// edited in the dialog so far.
#[test]
fn the_open_dialog_follows_a_setting_changed_behind_it() {
    let mut d = open_dialog(session_for(Setting::Default));
    for (field, value) in [("command", json!("sequence.addEdit")), ("pressed", json!("F9")), ("assign", json!(true)), ("remove", json!("Cmd+K"))] {
        d.ok("ui.dialog.set", json!({"dialog": "top", "field": field, "value": value}));
        d.frames(1);
    }
    show_fixed_keys(&mut d);
    for (key, value, setting) in [
        ("trim.selectionToolRollRipple", json!(true), Setting::TrimsWithoutKeys),
        ("trim.selectionToolRollRipple", json!(false), Setting::Default),
        ("timeline.mouseScrolling", json!("horizontal"), Setting::HorizontalWheel),
    ] {
        d.exec("prefs.set", json!({"key": key, "value": value}));
        d.frames(6);
        assert_eq!(rows_shown(&d), listed(setting), "{key} = {value}");
    }
    d.ok("ui.dialog.confirm", json!({"dialog": "top"}));
    d.frames(4);
    let commands = d.ok("engine.commands", json!({}));
    let add_edit = commands.as_array().into_iter().flatten().find(|c| c["id"] == "sequence.addEdit");
    let keys = add_edit.map(|c| c["shortcut"].to_string()).unwrap_or_default();
    assert!(keys.contains("F9"), "the edit made before the change is kept: {keys}");
}

/// Plays the cases `part` picks, each under `setting`, or under its own setting without one.
fn play(part: fn(&Case) -> bool, setting: Option<Setting>) {
    let mut failed = Vec::new();
    let mut played_any = false;
    for case in cases().into_iter().filter(part) {
        played_any = true;
        let played = std::panic::catch_unwind(|| {
            let mut d = Driver::start(case.tool, session_for(setting.unwrap_or(case.setting)));
            (case.play)(&mut d);
        });
        if played.is_err() {
            failed.push(format!("{}: {} [{}]", case.group, case.gesture, case.keys));
        }
    }
    assert!(played_any, "no rows to play");
    assert!(failed.is_empty(), "rows that do not do what they say: {failed:#?}");
}

#[test]
fn the_selection_tools_rows_do_what_they_say() {
    play(|c| c.group == "Selection tool", None);
}

#[test]
fn the_selection_tools_end_and_cut_rows_still_hold_with_the_trim_setting_on() {
    play(
        |c| c.group == "Selection tool" && (c.gesture.contains("a clip's end") || c.gesture.contains("cut")) && listed_under(c, Setting::TrimsWithoutKeys),
        Some(Setting::TrimsWithoutKeys),
    );
}

#[test]
fn the_other_tools_rows_do_what_they_say() {
    play(|c| c.group != "Selection tool" && c.group != "Every tool", None);
}

#[test]
fn the_rows_of_every_tool_do_what_they_say() {
    play(|c| c.group == "Every tool", None);
}
