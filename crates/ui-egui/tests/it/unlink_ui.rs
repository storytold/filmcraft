//! Headless UI tests of Unlink (#220, #1296): after unlinking from the timeline clip menu, the clip
//! that was right-clicked is the only one selected; from Cmd+L or Clip ▸ Link, the clip that was
//! clicked. A drag then moves it away from its former partner. `engine.execute` leaves the
//! selection alone.

use crate::support::{Drive, Launch, driver};
use filmcraft_engine::project::{ClipId, TrackItem};
use serde_json::json;

driver!(Driver);

impl Driver {
    fn item(&mut self, c: ClipId) -> TrackItem {
        self.app().session.active_sequence().unwrap().find_item(c).unwrap().1.clone()
    }

    fn selection(&mut self) -> Vec<ClipId> {
        let mut v = self.app().session.state.selection.clone();
        v.sort_by_key(|c| c.0);
        v
    }

    /// Right-click `clip` on the timeline and choose Link / Unlink from its menu.
    fn menu_link(&mut self, clip: ClipId) {
        self.ok("ui.click", json!({"id": format!("timeline.clip.{}", clip.0), "button": "right"}));
        self.frames(3);
        self.ok("ui.click", json!({"id": "timeline.clipMenu.clip.link"}));
        self.frames(3);
    }

    /// Click `clip` on the timeline; linked selection selects its partner too.
    fn click(&mut self, clip: ClipId) {
        self.ok("ui.click", json!({"id": format!("timeline.clip.{}", clip.0)}));
        self.frames(3);
    }

    fn sorted(mut v: Vec<ClipId>) -> Vec<ClipId> {
        v.sort_by_key(|c| c.0);
        v
    }

    /// A linked picture on V1 and its sound.
    fn linked_pair(&mut self) -> (ClipId, ClipId) {
        let seq = self.app().session.active_sequence().unwrap().clone();
        let v = seq.video_tracks[0].items.iter().find(|i| i.link.is_some()).expect("a linked clip");
        let a = seq.audio_tracks.iter().flat_map(|t| &t.items).find(|i| i.link == v.link).expect("its sound");
        (v.id, a.id)
    }
}

#[test]
fn unlinked_picture_drags_away_from_its_sound() {
    let mut d = Driver::demo();
    let (v, a) = d.linked_pair();
    let (v0, a0) = (d.item(v).start, d.item(a).start);
    d.menu_link(v);
    assert_eq!((d.item(v).link, d.item(a).link), (None, None), "unlinked");
    assert_eq!(d.selection(), [v], "only the right-clicked clip stays selected");
    // dragging the picture straight away leaves the sound where it was
    let id = format!("timeline.clip.{}", v.0);
    d.ok("ui.drag", json!({"from": {"id": id, "fx": 0.3}, "to": {"id": id, "fx": 0.6}, "steps": 12}));
    d.frames(4);
    assert_ne!(d.item(v).start, v0, "the picture moved");
    assert_eq!(d.item(a).start, a0, "its sound stayed");
}

#[test]
fn unlinking_from_the_sound_keeps_the_sound_selected_and_link_keeps_both() {
    let mut d = Driver::demo();
    let (v, a) = d.linked_pair();
    d.menu_link(a);
    assert_eq!(d.selection(), [a]);
    // Link again: select both, link from the menu; the selection is left alone
    d.ok("engine.execute", json!({"command": "timeline.select", "params": {"clips": [v.0, a.0]}}));
    d.menu_link(v);
    assert!(d.item(v).link.is_some() && d.item(v).link == d.item(a).link, "linked again");
    let mut both = vec![v, a];
    both.sort_by_key(|c| c.0);
    assert_eq!(d.selection(), both);
}

#[test]
fn cmd_l_keeps_the_clicked_clip_selected() {
    let mut d = Driver::demo();
    let (v, a) = d.linked_pair();
    d.click(a);
    assert_eq!(d.selection(), Driver::sorted(vec![v, a]), "clicking the sound selects the pair");
    d.ok("ui.key", json!({"key": "Cmd+L"}));
    d.frames(3);
    assert_eq!((d.item(v).link, d.item(a).link), (None, None), "unlinked");
    assert_eq!(d.selection(), [a], "the clicked sound stays selected, its picture does not");
}

#[test]
fn unlinking_a_selected_pair_from_its_sound_keeps_the_sound_selected() {
    // the pair is selected by clicking the picture, so the picture comes first in the selection
    let mut d = Driver::demo();
    let (v, a) = d.linked_pair();
    d.click(v);
    assert_eq!(d.selection(), Driver::sorted(vec![v, a]));
    d.menu_link(a);
    assert_eq!((d.item(v).link, d.item(a).link), (None, None), "unlinked");
    assert_eq!(d.selection(), [a], "the right-clicked sound is the one selected");
}

#[test]
fn cmd_l_on_a_grouped_pair_keeps_only_the_clicked_clip_selected() {
    // the pair also shares a group, which selection would otherwise bring back
    let mut d = Driver::demo();
    let (v, a) = d.linked_pair();
    d.click(a);
    d.exec("clip.group", json!({}));
    assert!(d.item(v).group.is_some() && d.item(v).group == d.item(a).group, "grouped");
    d.ok("ui.key", json!({"key": "Cmd+L"}));
    d.frames(3);
    assert_eq!((d.item(v).link, d.item(a).link), (None, None), "unlinked");
    assert_eq!(d.selection(), [a], "the grouped picture is not selected again");
}

#[test]
fn cmd_l_keeps_the_selected_captions() {
    let mut d = Driver::demo();
    let (v, a) = d.linked_pair();
    let cap = d.exec("captions.add", json!({"text": "Hello", "seconds": 1, "durationSeconds": 2}))["caption"].as_u64().unwrap();
    d.click(a);
    d.exec("captions.select", json!({"captions": [cap], "add": true}));
    assert_eq!(d.selection(), Driver::sorted(vec![v, a]));
    d.ok("ui.key", json!({"key": "Cmd+L"}));
    d.frames(3);
    assert_eq!((d.item(v).link, d.item(a).link), (None, None), "unlinked");
    assert_eq!(d.selection(), [a]);
    assert_eq!(d.app().session.state.caption_selection, [ClipId(cap)], "the caption stays selected");
}

#[test]
fn the_clip_menu_unlink_of_a_grouped_pair_keeps_the_right_clicked_clip_and_the_captions() {
    let mut d = Driver::demo();
    let (v, a) = d.linked_pair();
    let cap = d.exec("captions.add", json!({"text": "Hello", "seconds": 1, "durationSeconds": 2}))["caption"].as_u64().unwrap();
    d.click(v);
    d.exec("clip.group", json!({}));
    d.exec("captions.select", json!({"captions": [cap], "add": true}));
    d.menu_link(a);
    assert_eq!((d.item(v).link, d.item(a).link), (None, None), "unlinked");
    assert_eq!(d.selection(), [a], "only the right-clicked sound, not its grouped picture");
    assert_eq!(d.app().session.state.caption_selection, [ClipId(cap)], "the caption stays selected");
}

#[test]
fn engine_unlink_leaves_the_selection_alone() {
    let mut d = Driver::demo();
    let (v, a) = d.linked_pair();
    d.click(v);
    d.ok("engine.execute", json!({"command": "clip.link", "params": {}}));
    d.frames(3);
    assert_eq!((d.item(v).link, d.item(a).link), (None, None), "unlinked");
    assert_eq!(d.selection(), Driver::sorted(vec![v, a]), "scripts and agents keep their selection");
}
