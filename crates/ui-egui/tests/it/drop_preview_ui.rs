//! Dragging a Project item over the Timeline previews every track the drop fills (#1887): an item
//! with picture and sound shows a box on its video track and on its audio track, not only on the
//! row under the pointer, and the drop then lands on exactly the previewed tracks.

use std::collections::BTreeSet;

use crate::support::{Drive, builder, demo_session, driver, egui_rect, launch, save_snapshot, start, with_snapshots};
use filmcraft_project::{BinEntry, ItemId};
use serde_json::json;

driver!(Driver);

impl Driver {
    /// The demo project with a new, empty sequence open.
    fn demo() -> Self {
        let mut session = demo_session();
        session.execute("file.newSequence", json!({"name": "Drop preview", "width": 1280, "height": 720, "fps": 24})).expect("sequence");
        session.prefs.timeline.clip_mismatch_warning = false;
        let (harness, tx) = launch(session, with_snapshots(builder()));
        start(Driver { harness, tx })
    }
    fn ids(&mut self, prefix: &str) -> BTreeSet<String> {
        let v = self.ok("ui.elements", json!({"prefix": prefix}));
        v.as_array().unwrap().iter().filter_map(|e| e["id"].as_str().map(str::to_string)).collect()
    }
    fn rect(&mut self, id: &str) -> egui::Rect {
        egui_rect(self.expect_rect(id))
    }
    fn send(&mut self, e: egui::Event) {
        self.harness.input_mut().events.push(e);
        self.frames(1);
    }
    /// The demo's Footage bin open in the Project panel's list view: an item in it carrying
    /// `video` / `audio`, and its row's centre.
    fn footage_item(&mut self, video: bool, audio: bool) -> Option<(ItemId, egui::Pos2)> {
        let p = &self.harness.state().session.project;
        let bin = p.root.children.iter().find_map(|e| if let BinEntry::Bin(b) = e { (b.name == "Footage").then(|| b.clone()) } else { None })?;
        let item = bin.children.iter().find_map(|e| match e {
            BinEntry::Item(i) if p.source_streams(*i) == (video, audio) => Some(*i),
            _ => None,
        })?;
        self.ok("ui.panel.show", json!({"panel": "Project"}));
        self.ok("engine.execute", json!({"command": "project.view.set", "params": {"view": "list"}}));
        self.ok("ui.menu.invoke", json!({"id": "projectPanel.openBin", "params": {"bin": bin.id.0, "how": "inPlace"}}));
        self.frames(4);
        let row = self.rect(&format!("project.item.{}", item.0));
        Some((item, row.center()))
    }
    /// Drag from `from` to 60 px into the clip area of the track row labelled `track`; returns the
    /// drop previews shown there while the button is still down, then drops.
    fn drag_to_track(&mut self, from: egui::Pos2, track: &str) -> BTreeSet<String> {
        let row = self.rect(&format!("timeline.track.{track}.target"));
        let panel = self.rect("panel.Timeline");
        let to = egui::pos2(panel.min.x + self.harness.state().ui.timeline.header_w + 60.0, row.center().y);
        let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
        self.send(egui::Event::PointerMoved(from));
        self.send(button(from, true));
        for k in 1..=12 {
            self.send(egui::Event::PointerMoved(from.lerp(to, k as f32 / 12.0)));
        }
        self.frames(2);
        let shown = self.ids("timeline.dropPreview.");
        self.snapshot(&format!("drop-preview-over-{track}"));
        self.send(button(to, false));
        self.frames(4);
        shown
    }
    fn snapshot(&mut self, name: &str) {
        save_snapshot(self, 0, &format!("{name}.png"));
    }
    /// Drag the Project selection from `from` to 60 px into A1's clip area and drop it: the drop preview boxes on A1
    /// while the button was down (left to right) and the clips placed on A1 as `(start, duration)` ticks, two of each.
    fn drag_selection_to_a1(&mut self, from: egui::Pos2, snapshot: &str) -> (Vec<egui::Rect>, Vec<(i64, i64)>) {
        let row = self.rect("timeline.track.A1.target");
        let panel = self.rect("panel.Timeline");
        let to = egui::pos2(panel.min.x + self.harness.state().ui.timeline.header_w + 60.0, row.center().y);
        let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
        self.send(egui::Event::PointerMoved(from));
        self.send(button(from, true));
        for k in 1..=12 {
            self.send(egui::Event::PointerMoved(from.lerp(to, k as f32 / 12.0)));
        }
        self.frames(2);
        let mut boxes: Vec<egui::Rect> = self.elements("timeline.dropPreview.A1").iter().map(|e| egui_rect(crate::support::rect_of(e))).collect();
        boxes.sort_by(|a, b| a.min.x.total_cmp(&b.min.x));
        self.snapshot(snapshot);
        self.send(button(to, false));
        self.frames(4);

        let q = self.harness.state().session.active_sequence().unwrap();
        let mut placed: Vec<_> = q.audio_tracks[0].items.iter().map(|c| (c.start.0, c.duration.0)).collect();
        placed.sort();
        assert_eq!(placed.len(), 2, "the drop places two clips on A1: {placed:?}");
        assert_eq!(boxes.len(), 2, "one box for each clip the drop places: {boxes:?}");
        (boxes, placed)
    }
    /// "V2" / "A1" labels of the active sequence's tracks that hold a clip of `item`.
    fn tracks_holding(&self, item: ItemId) -> BTreeSet<String> {
        let q = self.harness.state().session.active_sequence().unwrap();
        let named = |letter: char, tracks: &[filmcraft_project::Track]| {
            tracks
                .iter()
                .enumerate()
                .filter(|(_, t)| t.items.iter().any(|c| c.item == item))
                .map(move |(k, _)| format!("{letter}{}", k + 1))
                .collect::<Vec<_>>()
        };
        named('V', &q.video_tracks).into_iter().chain(named('A', &q.audio_tracks)).collect()
    }
}

fn previews(tracks: &[&str]) -> BTreeSet<String> {
    tracks.iter().map(|t| format!("timeline.dropPreview.{t}")).collect()
}

#[test]
fn a_clip_with_picture_and_sound_previews_its_video_and_audio_tracks() {
    for (hover, expected) in [("V2", ["V2", "A2"]), ("A1", ["V1", "A1"])] {
        let mut d = Driver::demo();
        let (item, from) = d.footage_item(true, true).expect("the demo has a clip with picture and sound");
        let shown = d.drag_to_track(from, hover);
        assert_eq!(shown, previews(&expected), "hovering {hover}");
        let placed: BTreeSet<String> = d.tracks_holding(item).into_iter().map(|t| format!("timeline.dropPreview.{t}")).collect();
        assert_eq!(placed, shown, "the drop lands on the previewed tracks (hovering {hover})");
    }
}

#[test]
fn a_picture_only_item_over_an_audio_track_previews_the_video_track_it_goes_to() {
    let mut d = Driver::demo();
    let made = d.ok("engine.execute", json!({"command": "file.newColorMatte", "params": {"width": 64, "height": 36, "color": "#ff0000"}}));
    let item = ItemId(made["item"].as_u64().expect("a color matte"));
    assert_eq!(d.harness.state().session.project.source_streams(item), (true, false));
    d.ok("ui.panel.show", json!({"panel": "Project"}));
    d.ok("engine.execute", json!({"command": "project.view.set", "params": {"view": "list"}}));
    d.frames(4);
    let from = d.rect(&format!("project.item.{}", item.0)).center();
    let shown = d.drag_to_track(from, "A2");
    assert_eq!(shown, previews(&["V2"]));
    assert_eq!(d.tracks_holding(item), ["V2".to_string()].into_iter().collect());
}

/// Review on #2151: with the nest toggle off a sequence edits in as its clips, one track per
/// source track, counted from the track it is dropped on. Dropped on V2 (not V1), the previewed
/// rows are the rows the clips land on.
#[test]
fn a_sequence_dropped_unnested_on_v2_previews_the_tracks_its_clips_land_on() {
    let mut d = Driver::demo();
    d.ok("engine.execute", json!({"command": "sequence.nestSequences", "params": {"on": false}}));
    let (seq, bin) = {
        let s = &d.harness.state().session;
        let p = &s.project;
        let bin = p
            .root
            .children
            .iter()
            .find_map(|e| if let BinEntry::Bin(b) = e { (b.name == "Sequences").then(|| b.clone()) } else { None })
            .expect("the demo's Sequences bin");
        let seq = bin
            .children
            .iter()
            .find_map(|e| match e {
                BinEntry::Item(i) if p.sequence(*i).is_some() && Some(*i) != s.state.active_sequence => Some(*i),
                _ => None,
            })
            .expect("the demo sequence");
        (seq, bin.id)
    };
    d.ok("ui.panel.show", json!({"panel": "Project"}));
    d.ok("engine.execute", json!({"command": "project.view.set", "params": {"view": "list"}}));
    d.ok("ui.menu.invoke", json!({"id": "projectPanel.openBin", "params": {"bin": bin.0, "how": "inPlace"}}));
    d.frames(4);
    let from = d.rect(&format!("project.item.{}", seq.0)).center();
    let shown = d.drag_to_track(from, "V2");
    let filled: BTreeSet<String> = {
        let q = d.harness.state().session.active_sequence().unwrap();
        let named = |letter: char, tracks: &[filmcraft_project::Track]| {
            tracks
                .iter()
                .enumerate()
                .filter(|(_, t)| !t.items.is_empty())
                .map(move |(k, _)| format!("timeline.dropPreview.{letter}{}", k + 1))
                .collect::<Vec<_>>()
        };
        named('V', &q.video_tracks).into_iter().chain(named('A', &q.audio_tracks)).collect()
    };
    assert!(filled.len() > 2, "the demo sequence spans several tracks: {filled:?}");
    assert!(!filled.contains("timeline.dropPreview.V1"), "nothing lands below the drop track: {filled:?}");
    assert_eq!(shown, filled, "the previewed rows are the rows the clips land on");
}

/// Two Project items with sound, selected together, dragged over A1 and dropped: the drop preview boxes on A1 while
/// the button was down (left to right), the clips placed on A1 as `(start, duration)` ticks, and the zoom in points
/// per second. With `first_in_frames` the drop goes on a new sequence whose frame rate makes the first item that many
/// frames long, else on a 24 fps one.
fn drag_two_items(first_in_frames: Option<f64>) -> (Vec<egui::Rect>, Vec<(i64, i64)>, f64) {
    let mut d = Driver::demo();
    let (first, from) = d.footage_item(false, true).or_else(|| d.footage_item(true, true)).expect("the demo has an item with sound");
    let second = {
        let p = &d.harness.state().session.project;
        let with_sound = |i: &ItemId| *i != first && p.source_streams(*i).1 && p.item(*i).is_some_and(|it| it.duration().0 > 0);
        p.root.children.iter().find_map(|e| if let BinEntry::Bin(b) = e { Some(b) } else { None }).into_iter().flat_map(|b| &b.children).find_map(|e| match e {
            BinEntry::Item(i) if with_sound(i) => Some(*i),
            _ => None,
        })
    };
    let second = second.expect("the demo's first bin has a second item with sound");
    let long = [first, second].map(|i| d.harness.state().session.project.item(i).unwrap().duration().0);
    if let Some(frames) = first_in_frames {
        let fps = frames * filmcraft_time::TICKS_PER_SECOND as f64 / long[0] as f64;
        d.ok("engine.execute", json!({"command": "file.newSequence", "params": {"name": "Coarse", "width": 1280, "height": 720, "fps": fps}}));
        d.frames(3);
    }
    // zoomed out until both are about 400 px long together, so no preview is cut off by the view
    let pps = 400.0 * filmcraft_time::TICKS_PER_SECOND as f64 / (long[0] + long[1]) as f64;
    let time = &mut d.harness.state_mut().ui.timeline.time;
    (time.points_per_second, time.start) = (pps, filmcraft_time::Tick::ZERO);
    d.ok("engine.execute", json!({"command": "project.select", "params": {"items": [first.0, second.0]}}));
    d.frames(3);

    let (boxes, placed) = d.drag_selection_to_a1(from, &format!("drop-preview-of-two-items{}", if first_in_frames.is_some() { "-coarse" } else { "" }));
    (boxes, placed, pps)
}

/// Several Project items dragged together preview every clip the drop places: a box for each on the track, one after
/// the other and as long as its own clip, where a single box stood for the first item alone.
#[test]
fn several_dragged_items_preview_each_clip_one_after_the_other() {
    let (boxes, placed, _) = drag_two_items(None);
    assert!((boxes[1].min.x - boxes[0].max.x).abs() < 1.5, "the second box starts where the first ends: {boxes:?}");
    let (shown, real) = (boxes[1].width() / boxes[0].width(), placed[1].1 as f32 / placed[0].1 as f32);
    assert!((shown / real - 1.0).abs() < 0.05, "each box is as long as its clip: {shown} shown, {real} placed");
}

/// Placement puts each clip's start and end on the frame grid and starts the next clip where that one ended, so the
/// preview does too: on a sequence whose frames are so long that the first item lasts two and a half of them, its end
/// rounds by half a frame, and the second box still starts as far after the first as the second clip starts after the
/// first.
#[test]
fn several_dragged_items_preview_each_clip_on_the_frame_grid() {
    let (boxes, placed, pps) = drag_two_items(Some(2.5));
    let px = |ticks: i64| (ticks as f64 * pps / filmcraft_time::TICKS_PER_SECOND as f64) as f32;
    let (shown, real) = (boxes[1].min.x - boxes[0].min.x, px(placed[1].0 - placed[0].0));
    assert!((shown - real).abs() < 1.5, "the second box starts where the second clip is placed: {shown} px shown, {real} px placed");
}

/// With the nest toggle off a sequence goes in as its picture and sound clips, as long as they are: captions that run
/// past them are left out, and their end is not rounded to the frame grid. Dragged with another item onto a sequence
/// whose frames are so long that those clips last 2.7 of them, the sequence's box ends where its clips end, not where
/// its captions end or on a frame, and the second box starts where the drop puts the second clip.
#[test]
fn an_unnested_sequence_dragged_with_another_item_previews_its_clips_as_long_as_they_are() {
    let mut d = Driver::demo();
    d.ok("engine.execute", json!({"command": "sequence.nestSequences", "params": {"on": false}}));
    let (media, _) = d.footage_item(false, true).or_else(|| d.footage_item(true, true)).expect("the demo has an item with sound");
    let footage = {
        let p = &d.harness.state().session.project;
        p.root.children.iter().find_map(|e| if let BinEntry::Bin(b) = e { (b.name == "Footage").then_some(b.id) } else { None }).expect("the Footage bin")
    };
    // a sequence in the Footage bin holding the item from its start, with a caption running twice as long
    let made =
        d.ok("engine.execute", json!({"command": "file.newSequence", "params": {"name": "Captioned", "fps": 24, "fromItem": media.0, "bin": footage.0}}));
    let source = ItemId(made["sequence"].as_u64().expect("a sequence"));
    let clips_end = {
        let q = d.harness.state().session.project.sequence(source).unwrap();
        q.video_tracks.iter().chain(&q.audio_tracks).map(|t| t.end().0).max().unwrap()
    };
    let caption_seconds = 2.0 * clips_end as f64 / filmcraft_time::TICKS_PER_SECOND as f64;
    d.ok("engine.execute", json!({"command": "captions.add", "params": {"time": 0, "durationSeconds": caption_seconds}}));
    let source_len = d.harness.state().session.project.item(source).unwrap().duration().0;
    assert!(source_len > clips_end * 3 / 2, "the captions run past the clips: {source_len} against {clips_end}");

    let fps = 2.7 * filmcraft_time::TICKS_PER_SECOND as f64 / clips_end as f64;
    d.ok("engine.execute", json!({"command": "file.newSequence", "params": {"name": "Coarse", "width": 1280, "height": 720, "fps": fps}}));
    let media_len = d.harness.state().session.project.item(media).unwrap().duration().0;
    let pps = 400.0 * filmcraft_time::TICKS_PER_SECOND as f64 / (clips_end + media_len) as f64;
    let time = &mut d.harness.state_mut().ui.timeline.time;
    (time.points_per_second, time.start) = (pps, filmcraft_time::Tick::ZERO);
    d.ok("engine.execute", json!({"command": "project.select", "params": {"items": [source.0, media.0]}}));
    d.frames(4);
    let from = d.rect(&format!("project.item.{}", source.0)).center();
    let (boxes, placed) = d.drag_selection_to_a1(from, "drop-preview-of-an-unnested-sequence-and-an-item");

    let px = |ticks: i64| (ticks as f64 * pps / filmcraft_time::TICKS_PER_SECOND as f64) as f32;
    assert_eq!(placed[0].1, clips_end, "the sequence's clip goes in as long as it is: {placed:?}");
    let (shown, real) = (boxes[0].width(), px(placed[0].1));
    assert!((shown - real).abs() < 1.5, "the sequence's box is as long as its placed clip: {shown} px shown, {real} px placed");
    let (shown, real) = (boxes[1].min.x - boxes[0].min.x, px(placed[1].0 - placed[0].0));
    assert!((shown - real).abs() < 1.5, "the second box starts where the second clip is placed: {shown} px shown, {real} px placed");
}
