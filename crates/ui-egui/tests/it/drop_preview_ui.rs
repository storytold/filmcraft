//! Dragging a Project item over the Timeline previews every track the drop fills (#1887): an item
//! with picture and sound shows a box on its video track and on its audio track, not only on the
//! row under the pointer, and the drop then lands on exactly the previewed tracks.

use std::collections::{BTreeMap, BTreeSet};

use crate::support::{Drive, builder, demo_session, driver, egui_rect, launch, painted_texts, save_snapshot, start, with_snapshots};
use filmcraft_project::{BinEntry, ItemId, TrackKind};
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
        self.drag_bands(from, track, egui::Modifiers::NONE).0.into_keys().collect()
    }
    /// [`Self::drag_to_track`] with `modifiers` held: each preview's rect by its id, and how many
    /// "Insert" tags are painted.
    fn drag_bands(&mut self, from: egui::Pos2, track: &str, modifiers: egui::Modifiers) -> (BTreeMap<String, egui::Rect>, usize) {
        let y = self.rect(&format!("timeline.track.{track}.target")).center().y;
        self.drag_bands_at(from, y, track, modifiers)
    }
    /// [`Self::drag_bands`] to the height `y`, which the snapshot calls `place`.
    fn drag_bands_at(&mut self, from: egui::Pos2, y: f32, place: &str, modifiers: egui::Modifiers) -> (BTreeMap<String, egui::Rect>, usize) {
        let panel = self.rect("panel.Timeline");
        let to = egui::pos2(panel.min.x + self.harness.state().ui.timeline.header_w + 60.0, y);
        let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers };
        self.send(egui::Event::PointerMoved(from));
        self.send(button(from, true));
        self.send(egui::Event::ModifiersChanged(modifiers));
        for k in 1..=12 {
            self.send(egui::Event::PointerMoved(from.lerp(to, k as f32 / 12.0)));
        }
        self.frames(2);
        let shown = self.ids("timeline.dropPreview.").into_iter().map(|id| (id.clone(), self.rect(&id))).collect();
        let tags = painted_texts(&self.harness).iter().filter(|t| t.galley.text() == "Insert").count();
        self.snapshot(&format!("drop-preview-over-{place}"));
        self.send(button(to, false));
        self.send(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
        self.frames(4);
        (shown, tags)
    }
    /// A new sequence `name` that holds `picture` / `sound` seconds of `item`'s streams, next to `item`
    /// in a bin of their own that the Project panel lists. The sequence being edited stays open, with
    /// the nest toggle and A1's source patch off. Returns the new sequence and the row of `item`.
    fn beside_a_sequence(&mut self, name: &str, item: ItemId, picture: Option<f64>, sound: Option<f64>) -> (ItemId, egui::Pos2) {
        let made = self.closed_sequence(name, 24, item, picture, sound);
        (made, self.listed_together(&[item, made], item))
    }
    /// A new sequence `name` at `fps` that holds `picture` / `sound` seconds of `item`'s streams; the
    /// sequence being edited stays open.
    fn closed_sequence(&mut self, name: &str, fps: u32, item: ItemId, picture: Option<f64>, sound: Option<f64>) -> ItemId {
        let edited = self.harness.state().session.state.active_sequence.expect("a sequence is open");
        self.ok("engine.execute", json!({"command": "file.newSequence", "params": {"name": name, "width": 1280, "height": 720, "fps": fps}}));
        let made = self.harness.state().session.state.active_sequence.expect("the new sequence is open");
        for (seconds, video) in [(picture, true), (sound, false)] {
            if let Some(seconds) = seconds {
                let duration = filmcraft_time::Tick::from_seconds_f64(seconds).0;
                let params = json!({"item": item.0, "time": 0, "duration": duration, "video": video, "audio": !video});
                self.ok("engine.execute", json!({"command": "timeline.place", "params": params}));
            }
        }
        self.ok("engine.execute", json!({"command": "sequence.open", "params": {"item": edited.0}}));
        made
    }
    /// `items` in a bin of their own that the Project panel lists, with the nest toggle and A1's source
    /// patch off. Returns the row of `dragged`.
    fn listed_together(&mut self, items: &[ItemId], dragged: ItemId) -> egui::Pos2 {
        self.ok("engine.execute", json!({"command": "sequence.nestSequences", "params": {"on": false}}));
        self.ok("engine.execute", json!({"command": "timeline.setTargeting", "params": {"track": "A1", "sourcePatch": false}}));
        self.ok("engine.execute", json!({"command": "file.newBin", "params": {"name": "Dropped"}}));
        let bin = {
            let p = &self.harness.state().session.project;
            p.root.children.iter().find_map(|e| if let BinEntry::Bin(b) = e { (b.name == "Dropped").then_some(b.id) } else { None }).expect("the new bin")
        };
        self.ok("engine.execute", json!({"command": "project.moveToBin", "params": {"items": items.iter().map(|i| i.0).collect::<Vec<_>>(), "bin": bin.0}}));
        self.ok("ui.menu.invoke", json!({"id": "projectPanel.openBin", "params": {"bin": bin.0, "how": "inPlace"}}));
        self.ok("ui.set", json!({"timeline": {"pps": 10.0, "scroll": 0.0}}));
        self.frames(4);
        self.rect(&format!("project.item.{}", dragged.0)).center()
    }
    fn snapshot(&mut self, name: &str) {
        save_snapshot(self, 0, &format!("{name}.png"));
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

/// #4916: with A1's source patch off, a clip with picture and sound dropped on V1 previews and
/// places its picture only.
#[test]
fn an_unpatched_audio_track_keeps_the_sound_out_of_a_drop() {
    let mut d = Driver::demo();
    d.ok("engine.execute", json!({"command": "timeline.setTargeting", "params": {"track": "A1", "sourcePatch": false}}));
    let (item, from) = d.footage_item(true, true).expect("the demo has a clip with picture and sound");
    let shown = d.drag_to_track(from, "V1");
    assert_eq!(shown, previews(&["V1"]), "no band on the unpatched audio track");
    assert_eq!(d.tracks_holding(item), ["V1".to_string()].into_iter().collect(), "only the picture is placed");
}

/// #4916: a selection of a clip with picture and sound and a sound-only clip, dropped on V1 with A1's
/// source patch off, previews and places the first one's picture and the sound-only clip on its sound
/// track: the stream decision is made for each clip, and nothing is refused.
#[test]
fn an_unpatched_audio_track_leaves_out_the_sound_of_each_clip_with_a_picture_only() {
    let mut d = Driver::demo();
    d.ok("engine.execute", json!({"command": "timeline.setTargeting", "params": {"track": "A1", "sourcePatch": false}}));
    // the demo's sound-only clip lives in the Audio bin: bring it next to the footage, so one list holds both
    let (sound_only, footage) = {
        let p = &d.harness.state().session.project;
        let bin = |name: &str| p.root.children.iter().find_map(|e| if let BinEntry::Bin(b) = e { (b.name == name).then(|| b.clone()) } else { None });
        let sound = bin("Audio").and_then(|b| {
            b.children.iter().find_map(|e| match e {
                BinEntry::Item(i) if p.source_streams(*i) == (false, true) => Some(*i),
                _ => None,
            })
        });
        (sound.expect("the demo has a clip with sound only"), bin("Footage").expect("the demo has a Footage bin").id)
    };
    d.ok("engine.execute", json!({"command": "project.moveToBin", "params": {"items": [sound_only.0], "bin": footage.0}}));
    let (with_picture, from) = d.footage_item(true, true).expect("the demo has a clip with picture and sound");
    d.ok("engine.execute", json!({"command": "project.select", "params": {"items": [with_picture.0, sound_only.0]}}));
    d.frames(2);
    let shown = d.drag_to_track(from, "V1");
    assert_eq!(d.tracks_holding(with_picture), ["V1".to_string()].into_iter().collect(), "its sound stays out");
    assert_eq!(d.tracks_holding(sound_only), ["A1".to_string()].into_iter().collect(), "the sound-only clip is still placed");
    // the clips go in the Project panel's order, and the second one's band is numbered
    let q = d.harness.state().session.active_sequence().unwrap();
    let picture_first = q.video_tracks[0].items[0].start < q.audio_tracks[0].items[0].start;
    let expected = if picture_first { ["V1", "A1.2"] } else { ["A1", "V1.2"] };
    assert_eq!(shown, previews(&expected), "the picture of one clip and the sound of the other");
}

/// Several clips dropped together preview where each one lands: end to end, a clip with In and Out
/// marks as long as its marked part (at least one frame), and one Insert tag for the whole drop while
/// Cmd is held.
#[test]
fn several_clips_preview_end_to_end_where_they_land() {
    for (modifiers, tags, short) in [(egui::Modifiers::NONE, 0, false), (egui::Modifiers::COMMAND, 1, false), (egui::Modifiers::NONE, 0, true)] {
        let mut d = Driver::demo();
        if short {
            // one marked source frame is less than half a frame of this sequence
            d.ok("engine.execute", json!({"command": "file.newSequence", "params": {"name": "Slow", "width": 1280, "height": 720, "fps": 10}}));
        }
        let (first, from) = d.footage_item(true, true).expect("the demo has a clip with picture and sound");
        let second = {
            let p = &d.harness.state().session.project;
            p.items.values().find(|i| i.id != first && i.as_media().is_some() && p.source_streams(i.id) == (true, true)).expect("another one").id
        };
        let mark = filmcraft_time::Tick::from_seconds_f64(2.0).0;
        // short: one source frame for the first, an Out mark before the In mark for the second
        let marks = if short { vec![(first, mark, mark), (second, 2 * mark, mark)] } else { vec![(first, mark, 2 * mark)] };
        for (item, mark_in, mark_out) in marks {
            d.ok("engine.execute", json!({"command": "project.setMarks", "params": {"item": item.0, "in": mark_in, "out": mark_out}}));
        }
        let pps = if short { 100.0 } else { 10.0 };
        d.ok("engine.execute", json!({"command": "project.select", "params": {"items": [first.0, second.0]}}));
        d.ok("ui.set", json!({"timeline": {"pps": pps, "scroll": 0.0}}));
        d.frames(4);
        let (shown, tagged) = d.drag_bands(from, "V1", modifiers);
        assert_eq!(shown.keys().cloned().collect::<BTreeSet<_>>(), previews(&["V1", "A1", "V1.2", "A1.2"]), "{modifiers:?}");
        assert_eq!(tagged, tags, "{modifiers:?}");
        let q = d.harness.state().session.active_sequence().unwrap();
        let origin = shown["timeline.dropPreview.V1"].min.x;
        for kind in [TrackKind::Video, TrackKind::Audio] {
            let clips = &q.tracks(kind)[0].items;
            assert_eq!(clips.iter().map(|c| c.item).collect::<BTreeSet<_>>(), [first, second].into_iter().collect(), "{kind:?}, {modifiers:?}");
            assert_eq!(clips.len(), 2, "{kind:?}, {modifiers:?}");
            let letter = if kind == TrackKind::Video { 'V' } else { 'A' };
            for (clip, suffix) in clips.iter().zip(["", ".2"]) {
                let band = shown[&format!("timeline.dropPreview.{letter}1{suffix}")];
                let x = |t: filmcraft_time::Tick| origin + (t - clips[0].start).seconds() as f32 * pps;
                assert!(
                    (band.min.x - x(clip.start)).abs() < 1.0 && (band.max.x - x(clip.end())).abs() < 1.0,
                    "{letter}1{suffix} shows {band:?}, its clip runs {} to {}",
                    x(clip.start),
                    x(clip.end())
                );
            }
        }
    }
}

/// #4916: a sequence dropped as its clips goes by the clips it has. With A1's source patch off, one
/// with sound only is placed on its sound track like any sound-only clip, one with no clips is left
/// out, and neither takes the clip dropped with it down.
#[test]
fn a_sequence_without_picture_dropped_unnested_does_not_refuse_the_clip_beside_it() {
    for (sound, expected) in [(Some(1.0), vec!["V1", "A1.2"]), (None, vec!["V1"])] {
        let mut d = Driver::demo();
        let (item, _) = d.footage_item(true, true).expect("the demo has a clip with picture and sound");
        let (made, from) = d.beside_a_sequence("zz no picture", item, None, sound);
        d.ok("engine.execute", json!({"command": "project.select", "params": {"items": [item.0, made.0]}}));
        d.frames(2);
        let shown = d.drag_to_track(from, "V1");
        assert_eq!(shown, previews(&expected), "sound {sound:?}");
        let q = d.harness.state().session.active_sequence().unwrap();
        assert_eq!(q.video_tracks[0].items.iter().map(|c| c.item).collect::<Vec<_>>(), [item], "the clip's picture is placed, sound {sound:?}");
        assert_eq!(q.audio_tracks[0].items.len(), usize::from(sound.is_some()), "the sequence's sound, sound {sound:?}");
    }
}

/// #4916: when the sound left out of a sequence dropped as its clips runs longer than its picture, the
/// next clip previews where it lands: at the end of the picture.
#[test]
fn a_clip_after_an_unnested_sequence_previews_at_the_end_of_what_is_placed() {
    let mut d = Driver::demo();
    let (item, _) = d.footage_item(true, true).expect("the demo has a clip with picture and sound");
    let (made, from) = d.beside_a_sequence("0 short picture", item, Some(1.0), Some(3.0));
    d.ok("engine.execute", json!({"command": "project.select", "params": {"items": [made.0, item.0]}}));
    d.frames(2);
    let (shown, _) = d.drag_bands(from, "V1", egui::Modifiers::NONE);
    assert_eq!(shown.keys().cloned().collect::<BTreeSet<_>>(), previews(&["V1", "V1.2"]));
    let q = d.harness.state().session.active_sequence().unwrap();
    let clips = &q.video_tracks[0].items;
    assert_eq!(clips.len(), 2);
    assert_eq!(clips[0].duration, filmcraft_time::Tick::from_seconds_f64(1.0), "the sequence goes first");
    assert_eq!(clips[1].start, clips[0].end(), "the next clip follows the picture");
    assert_v1_bands_are_its_clips(&d, &shown, 10.0);
}

/// The bands "V1" and "V1.2" of a drop stand where the two clips now on V1 are, at `pps` pixels a second.
fn assert_v1_bands_are_its_clips(d: &Driver, shown: &BTreeMap<String, egui::Rect>, pps: f32) {
    let clips = &d.harness.state().session.active_sequence().unwrap().video_tracks[0].items;
    assert_eq!(clips.len(), 2);
    let origin = shown["timeline.dropPreview.V1"].min.x;
    for (clip, name) in clips.iter().zip(["V1", "V1.2"]) {
        let band = shown[&format!("timeline.dropPreview.{name}")];
        let x = |t: filmcraft_time::Tick| origin + (t - clips[0].start).seconds() as f32 * pps;
        let (from, to) = (x(clip.start), x(clip.end()));
        assert!((band.min.x - from).abs() < 1.0 && (band.max.x - to).abs() < 1.0, "{name} shows {band:?}, its clip runs {from} to {to}");
    }
}

/// #4916: what follows a sequence dropped as its clips goes from where they end, also between two
/// frames, and one dropped as one clip with nothing in it takes one frame: each band is where its clip
/// lands, to the frame.
#[test]
fn the_clip_after_a_sequence_previews_on_the_frame_it_lands_on() {
    let secs = |frames: f64| Some(frames / 60.0);
    // 62 and 64 frames at 60 fps are 24.8 and 25.6 frames of the 24 fps sequence being edited
    for (nested, first, second) in [(false, secs(62.0), secs(64.0)), (true, None, secs(60.0))] {
        let mut d = Driver::demo();
        let (item, _) = d.footage_item(true, true).expect("the demo has a clip with picture and sound");
        let first = d.closed_sequence("0 first", 60, item, first, None);
        let second = d.closed_sequence("1 second", 60, item, second, None);
        let from = d.listed_together(&[first, second], second);
        d.ok("engine.execute", json!({"command": "sequence.nestSequences", "params": {"on": nested}}));
        d.ok("engine.execute", json!({"command": "project.select", "params": {"items": [first.0, second.0]}}));
        d.ok("ui.set", json!({"timeline": {"pps": 100.0, "scroll": 0.0}}));
        d.frames(4);
        let (shown, _) = d.drag_bands(from, "V1", egui::Modifiers::NONE);
        assert_eq!(shown.keys().cloned().collect::<BTreeSet<_>>(), previews(&["V1", "V1.2"]), "nested {nested}");
        assert_v1_bands_are_its_clips(&d, &shown, 100.0);
    }
}

/// #4916: dropped past the outer track, a sequence with clips of one kind and the clip after it
/// preview and fill one new track of each kind, and no empty track is added.
#[test]
fn an_unnested_sequence_dropped_past_the_outer_track_previews_each_new_track() {
    for above in [true, false] {
        let mut d = Driver::demo();
        let (item, _) = d.footage_item(true, true).expect("the demo has a clip with picture and sound");
        let (picture, sound) = if above { (None, Some(1.0)) } else { (Some(1.0), None) };
        let (made, from) = d.beside_a_sequence("0 one kind", item, picture, sound);
        d.ok("engine.execute", json!({"command": "project.select", "params": {"items": [made.0, item.0]}}));
        d.ok("ui.set", json!({"timeline": {"videoTrackHeight": 24, "audioTrackHeight": 24}}));
        d.frames(6);
        let count = {
            let q = d.harness.state().session.active_sequence().unwrap();
            assert_eq!(q.video_tracks.len(), q.audio_tracks.len());
            q.video_tracks.len()
        };
        let y = if above { d.rect(&format!("timeline.track.V{count}")).min.y - 6.0 } else { d.rect(&format!("timeline.track.A{count}")).max.y + 6.0 };
        let shown: BTreeSet<String> = d.drag_bands_at(from, y, if above { "new-video" } else { "new-audio" }, egui::Modifiers::NONE).0.into_keys().collect();
        let new = count + 1;
        // above: A1's patch is off, so the clip leaves its sound out
        let expected = if above { vec![format!("A{new}"), format!("V{new}.2")] } else { vec![format!("V{new}"), format!("V{new}.2"), format!("A{new}.2")] };
        assert_eq!(shown, previews(&expected.iter().map(String::as_str).collect::<Vec<_>>()), "above {above}");
        let q = d.harness.state().session.active_sequence().unwrap();
        assert_eq!((q.video_tracks.len(), q.audio_tracks.len()), (new, new), "above {above}: one new track of each kind");
        assert_eq!(q.video_tracks[count].items.len(), if above { 1 } else { 2 }, "above {above}");
        assert_eq!(q.audio_tracks[count].items.len(), 1, "above {above}");
    }
}
