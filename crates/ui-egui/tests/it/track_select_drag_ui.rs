//! The Track Select Forward tool (A) selects every clip from the pointer on, and a drag with it
//! moves them all (Premiere); before, the drag only selected and nothing moved. What it selected
//! also moves with a Selection-tool drag afterwards.

use std::collections::HashMap;

use crate::support::{Drive, Launch, driver};
use filmcraft_time::Tick;
use serde_json::json;

driver!(Driver);

impl Driver {
    fn rect(&mut self, id: &str) -> [f64; 4] {
        self.expect_rect(id)
    }
    /// Every clip's id → (start, end).
    fn spans(&mut self) -> HashMap<u64, (Tick, Tick)> {
        let q = self.harness.state().session.active_sequence().unwrap();
        q.all_tracks().flat_map(|t| t.items.iter()).map(|i| (i.id.0, (i.start, i.end()))).collect()
    }
}

/// The middle of the second clip on V1 (its ends carry transitions), and that clip's start: the clips before it stay put.
fn second_v1_clip(d: &mut Driver) -> (f64, f64, Tick) {
    let q = d.harness.state().session.active_sequence().unwrap().clone();
    let c = q.video_tracks[0].items.get(1).expect("a second clip on V1").clone();
    let r = d.rect(&format!("timeline.clip.{}", c.id.0));
    (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0, c.start)
}

/// Every clip that starts at or after `from` moved by the same positive offset; every clip that
/// ends at or before it stayed.
fn assert_moved_from(before: &HashMap<u64, (Tick, Tick)>, after: &HashMap<u64, (Tick, Tick)>, from: Tick) {
    let mut offset = None;
    for (id, &(s, e)) in before {
        let (s2, _) = after[id];
        if s >= from {
            let o = s2 - s;
            assert!(o > Tick::ZERO, "clip {id} at or after the click moved right");
            assert_eq!(*offset.get_or_insert(o), o, "clip {id} moved with the rest");
        } else if e <= from {
            assert_eq!(s2, s, "clip {id} before the click stayed");
        }
    }
    assert!(offset.is_some(), "there were clips after the click");
}

#[test]
fn a_drag_with_track_select_forward_moves_every_clip_after_the_pointer() {
    let mut d = Driver::demo();
    let (x, y, from) = second_v1_clip(&mut d);
    let before = d.spans();
    d.ok("ui.set", json!({"tool": "TrackSelectForward"}));
    d.ok("ui.drag", json!({"from": {"x": x, "y": y}, "to": {"x": x + 240.0, "y": y}, "steps": 12}));
    d.frames(3);
    let after = d.spans();
    assert_moved_from(&before, &after, from);
}

impl Driver {
    fn add_caption(&mut self, seconds: f64, text: &str) -> u64 {
        self.exec("captions.add", json!({"seconds": seconds, "durationSeconds": 1.0, "text": text}))["caption"].as_u64().expect("caption id")
    }
    /// Every caption on C1 as (text, start).
    fn caption_starts(&mut self) -> Vec<(String, Tick)> {
        let r = self.exec("captions.list", json!({}));
        let caps = r["tracks"][0]["captions"].as_array().expect("captions");
        caps.iter().map(|c| (c["text"].as_str().expect("text").to_string(), Tick(c["start"].as_i64().expect("start")))).collect()
    }
}

/// #3388: the captions after the pointer are selected with the clips and move by the same amount,
/// so the subtitles stay on the dialogue they belong to; those before it stay; one undo restores both.
#[test]
fn a_drag_with_track_select_forward_moves_the_captions_after_the_pointer_with_the_clips() {
    let mut d = Driver::demo();
    let (x, y, from) = second_v1_clip(&mut d);
    let clip_end = d.harness.state().session.active_sequence().unwrap().video_tracks[0].items[1].end().seconds();
    assert!(from.seconds() > 0.75, "room for a caption before the second clip");
    d.add_caption(from.seconds() - 0.75, "before");
    d.add_caption(clip_end + 0.5, "after one");
    d.add_caption(clip_end + 2.5, "after two");
    let clips_before = d.spans();
    let caps_before = d.caption_starts();
    let undo_before = d.harness.state().session.history.undo.len();

    d.ok("ui.set", json!({"tool": "TrackSelectForward"}));
    d.ok("ui.drag", json!({"from": {"x": x, "y": y}, "to": {"x": x + 240.0, "y": y}, "steps": 12}));
    d.frames(3);

    let clips_after = d.spans();
    assert_moved_from(&clips_before, &clips_after, from);
    let offset = clips_after.iter().filter(|(id, _)| clips_before[id].0 >= from).map(|(id, a)| a.0 - clips_before[id].0).next().expect("a moved clip");
    let caps_after = d.caption_starts();
    assert_eq!(caps_after.len(), caps_before.len());
    for ((text, was), (text_after, now)) in caps_before.iter().zip(&caps_after) {
        assert_eq!(text, text_after);
        let expected = if text == "before" { *was } else { *was + offset };
        assert_eq!(*now, expected, "caption `{text}` moved with the clips");
    }
    assert_eq!(d.harness.state().session.history.undo.len(), undo_before + 1, "clips and captions move in one undo step");

    d.exec("edit.undo", json!({}));
    assert_eq!(d.spans(), clips_before, "undo puts the clips back");
    assert_eq!(d.caption_starts(), caps_before, "and the captions");
}

/// Backward selects the captions that start before the pointer, Forward those that end after it,
/// Shift keeps to the clicked track (no caption track), and a locked caption track is left out.
#[test]
fn track_select_picks_the_captions_on_its_side_of_the_pointer() {
    let mut d = Driver::demo();
    let (x, y, from) = second_v1_clip(&mut d);
    let clip_end = d.harness.state().session.active_sequence().unwrap().video_tracks[0].items[1].end().seconds();
    assert!(from.seconds() > 0.75, "room for a caption before the second clip");
    let before = d.add_caption(from.seconds() - 0.75, "before");
    let after = d.add_caption(clip_end + 0.5, "after");
    let picked = |d: &mut Driver| -> Vec<u64> {
        let mut ids: Vec<u64> = d.harness.state().session.state.caption_selection.iter().map(|c| c.0).collect();
        ids.sort_unstable();
        ids
    };

    d.ok("ui.set", json!({"tool": "TrackSelectBackward"}));
    d.ok("ui.click", json!({"x": x, "y": y}));
    d.frames(2);
    assert_eq!(picked(&mut d), vec![before], "Backward: the caption before the pointer");

    d.ok("ui.set", json!({"tool": "TrackSelectForward"}));
    d.ok("ui.click", json!({"x": x, "y": y}));
    d.frames(2);
    assert_eq!(picked(&mut d), vec![after], "Forward: the caption after the pointer");

    d.ok("ui.click", json!({"x": x, "y": y, "modifiers": {"shift": true}}));
    d.frames(2);
    assert!(picked(&mut d).is_empty(), "Shift: only the clicked track, which has no captions");

    d.exec("captions.setTrack", json!({"track": "C1", "locked": true}));
    d.ok("ui.click", json!({"x": x, "y": y}));
    d.frames(2);
    assert!(picked(&mut d).is_empty(), "a locked caption track is left alone");
}

#[test]
fn clips_selected_with_track_select_forward_move_with_the_selection_tool() {
    let mut d = Driver::demo();
    let (x, y, from) = second_v1_clip(&mut d);
    let before = d.spans();
    d.ok("ui.set", json!({"tool": "TrackSelectForward"}));
    d.ok("ui.click", json!({"x": x, "y": y}));
    d.frames(2);
    assert!(d.harness.state().session.state.selection.len() > 1, "the click selected the clips after it");
    d.ok("ui.set", json!({"tool": "Selection"}));
    d.ok("ui.drag", json!({"from": {"x": x, "y": y}, "to": {"x": x + 240.0, "y": y}, "steps": 12}));
    d.frames(3);
    let after = d.spans();
    assert_moved_from(&before, &after, from);
}

#[test]
fn track_select_forward_skips_a_locked_music_track_and_still_moves_the_rest() {
    let mut d = Driver::demo();
    let (x, y, from) = second_v1_clip(&mut d);
    let q = d.harness.state().session.active_sequence().unwrap().clone();
    // the music on A2 runs under the whole edit; locking it keeps it in place (Premiere)
    let music: Vec<u64> = q.audio_tracks[1].items.iter().map(|i| i.id.0).collect();
    assert!(!music.is_empty(), "the demo project has music on A2");
    d.exec("timeline.setTrack", json!({"track": "A2", "locked": true}));
    let before = d.spans();
    d.ok("ui.set", json!({"tool": "TrackSelectForward"}));
    d.ok("ui.drag", json!({"from": {"x": x, "y": y}, "to": {"x": x + 240.0, "y": y}, "steps": 12}));
    d.frames(3);
    let after = d.spans();
    for id in &music {
        assert_eq!(before[id], after[id], "the music on the locked track stayed");
    }
    assert_moved_from(&before, &after, from);
}

impl Driver {
    /// The demo's sequence emptied, then 4 s of its first clip laid on each of these tracks at these seconds (picture on
    /// a video track, sound on an audio one), all on whole frames, with the Timeline showing 60 points a second from
    /// `scroll` seconds on: the clip ids in the order given.
    fn lay(&mut self, clips: &[(&str, f64)], scroll: f64) -> Vec<u64> {
        let item = self.exec("sequence.inspect", json!({}))["video"][0]["items"][0]["item"].clone();
        self.exec("edit.selectAll", json!({}));
        self.exec("edit.clear", json!({}));
        let ids = clips
            .iter()
            .map(|&(track, seconds)| {
                let had: Vec<u64> = self.spans().into_keys().collect();
                let video = track.starts_with('V');
                let (at, duration) = (self.frame(seconds).0, self.frame(4.0).0);
                self.exec(
                    "timeline.place",
                    json!({"item": item, "track": track, "time": at, "sourceIn": 0, "duration": duration, "video": video, "audio": !video}),
                );
                self.spans().into_keys().find(|id| !had.contains(id)).expect("a placed clip")
            })
            .collect();
        self.exec("playhead.set", json!({"seconds": 60.0}));
        self.ok("ui.set", json!({"tool": "Selection", "timeline": {"pps": 60.0, "scroll": scroll}}));
        self.frames(3);
        ids
    }
    /// The frame nearest `seconds`.
    fn frame(&self, seconds: f64) -> Tick {
        self.harness.state().session.active_sequence().unwrap().settings.frame_rate.snap_nearest(Tick::from_seconds_f64(seconds))
    }
    /// Drags `clip` from its middle `seconds` to the left, with these keys held.
    fn drag_left(&mut self, clip: u64, seconds: f64, modifiers: serde_json::Value) {
        let r = self.rect(&format!("timeline.clip.{clip}"));
        let (x, y) = (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
        self.ok("ui.drag", json!({"from": {"x": x, "y": y}, "to": {"x": x - seconds * 60.0, "y": y}, "steps": 12, "modifiers": modifiers}));
        self.frames(3);
    }
}

/// A selected pair whose sound starts the sequence cannot go left: the picture does not move without it, and a copy drag
/// does not lay copies over the two.
#[test]
fn a_selection_that_starts_the_sequence_does_not_move_left_in_part() {
    let mut d = Driver::demo();
    let ids = d.lay(&[("A1", 0.0), ("V1", 6.0)], 0.0);
    d.exec("timeline.select", json!({"clips": ids, "linked": false}));
    d.frames(2);
    let before = d.spans();
    d.drag_left(ids[1], 1.0, json!({}));
    assert_eq!(d.spans(), before, "the picture stays with the sound");
    d.drag_left(ids[1], 1.0, json!({"alt": true}));
    assert_eq!(d.spans(), before, "no copy");
}

/// The first clip of the selection, scrolled out of view, still stops the move at the start of the sequence.
#[test]
fn a_selection_stops_where_its_first_clip_out_of_view_reaches_the_start() {
    let mut d = Driver::demo();
    let ids = d.lay(&[("V1", 1.0), ("V1", 40.0)], 35.0);
    d.exec("timeline.select", json!({"clips": ids, "linked": false}));
    d.frames(2);
    let (first, second) = (d.frame(1.0), d.frame(40.0));
    d.drag_left(ids[1], 5.0, json!({}));
    let after = d.spans();
    assert_eq!((after[&ids[0]].0, after[&ids[1]].0), (Tick::ZERO, second - first), "both by the room the first one had");
}

/// A Track Select drag pulled past the start stops where the first clip or caption it takes reaches it, and everything
/// keeps its distance.
#[test]
fn a_track_select_drag_past_the_start_keeps_the_distances() {
    let mut d = Driver::demo();
    let ids = d.lay(&[("A1", 1.0), ("V1", 2.0)], 0.0);
    let (sound, picture) = (d.frame(1.0), d.frame(2.0));
    d.ok("ui.set", json!({"tool": "TrackSelectForward"}));
    d.drag_left(ids[1], 3.0, json!({}));
    let after = d.spans();
    assert_eq!((after[&ids[0]].0, after[&ids[1]].0), (Tick::ZERO, picture - sound));

    d.exec("edit.undo", json!({}));
    // long enough to reach past the pointer, so Forward picks it
    d.exec("captions.add", json!({"seconds": 0.5, "durationSeconds": 4.0, "text": "first"}));
    d.frames(3);
    let captions = d.caption_starts();
    let rate = d.harness.state().session.active_sequence().unwrap().settings.frame_rate;
    d.drag_left(ids[1], 3.0, json!({}));
    let (after, moved) = (d.spans(), d.caption_starts());
    let by = moved[0].1 - captions[0].1;
    assert!(moved[0].1 >= Tick::ZERO && moved[0].1 < rate.tick_of(1), "the caption stops at the start: {moved:?}");
    assert_eq!((after[&ids[0]].0, after[&ids[1]].0), (sound + by, picture + by), "the clips go as far as the caption");
}

/// An insert moves no selected caption, so one at the start of the sequence does not hold the clips back, in the
/// preview or on release.
#[test]
fn an_insert_drag_is_not_held_back_by_a_selected_caption() {
    let mut d = Driver::demo();
    let ids = d.lay(&[("V1", 6.0)], 0.0);
    let caption = d.add_caption(0.0, "first");
    d.exec("timeline.select", json!({"clips": ids}));
    d.exec("captions.select", json!({"captions": [caption], "add": true}));
    d.frames(3);
    let captions = d.caption_starts();
    let clip = format!("timeline.clip.{}", ids[0]);
    let r = d.rect(&clip);
    let from = egui::pos2((r[0] + r[2] / 2.0) as f32, (r[1] + r[3] / 2.0) as f32);
    // Command (Control off macOS) is pressed once the drag is under way: held at the press it would toggle the clip
    let held = egui::Modifiers { command: true, mac_cmd: cfg!(target_os = "macos"), ctrl: !cfg!(target_os = "macos"), ..Default::default() };
    let button = |pos, pressed, modifiers| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers };
    let send = |d: &mut Driver, e: egui::Event| {
        d.harness.input_mut().events.push(e);
        d.frames(1);
    };
    send(&mut d, egui::Event::PointerMoved(from));
    send(&mut d, button(from, true, Default::default()));
    send(&mut d, egui::Event::PointerMoved(from - egui::vec2(20.0, 0.0)));
    send(&mut d, egui::Event::ModifiersChanged(held));
    let to = from - egui::vec2(120.0, 0.0);
    for k in 1..=10 {
        send(&mut d, egui::Event::PointerMoved((from - egui::vec2(20.0, 0.0)).lerp(to, k as f32 / 10.0)));
    }
    d.frames(2);
    let shown = d.rect(&clip)[0];
    send(&mut d, button(to, false, held));
    send(&mut d, egui::Event::ModifiersChanged(Default::default()));
    d.frames(3);
    let start = d.spans()[&ids[0]].0;
    assert!((start - d.frame(4.0)).abs() <= d.frame(0.05), "the clip lands 2 s to the left: {start:?}");
    assert!((d.rect(&clip)[0] - shown).abs() < 1.5, "the preview showed it there");
    assert_eq!(d.caption_starts(), captions, "the caption is not carried by the drag");
}
