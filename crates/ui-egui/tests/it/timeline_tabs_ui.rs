//! Headless UI tests of the Timeline's sequence tabs: every sequence keeps its own zoom, scroll
//! and track heights; a right-click on a tab opens its menu; tabs are reordered by dragging; a
//! project reopens with its tabs. Premiere's behaviour was observed in Premiere Pro 26.5.2.

use crate::support::{Drive, Launch, builder, demo_session, driver, save_snapshot, with_snapshots};
use filmcraft_engine::project::ItemId;
use serde_json::json;

driver! {
    Driver;
    const CLICK_SETTLE: usize = 3;
}

impl Driver {
    fn new() -> Self {
        <Self as Launch>::open(demo_session(), with_snapshots(builder()))
    }
}

impl Driver {
    fn snapshot(&mut self, name: &str) {
        save_snapshot(self, 3, &format!("{name}.png"));
    }

    fn rect(&mut self, id: &str) -> Option<[f64; 4]> {
        self.element_rect(id)
    }

    fn has(&mut self, id: &str) -> bool {
        self.rect(id).is_some()
    }

    fn new_sequence(&mut self, name: &str) -> u64 {
        let id = self.exec("file.newSequence", json!({"name": name}))["sequence"].as_u64().unwrap();
        self.frames(3);
        id
    }

    fn open(&mut self) -> Vec<u64> {
        self.app().session.state.open_sequences.iter().map(|i| i.0).collect()
    }

    fn active(&mut self) -> u64 {
        self.app().session.state.active_sequence.unwrap().0
    }

    /// (zoom, scroll, video track height) the Timeline panel is showing.
    fn view(&mut self) -> (f64, filmcraft_time::Tick, f32) {
        let v = &self.app().ui.timeline;
        (v.time.points_per_second, v.time.start, v.video_track_h)
    }

    fn show(&mut self, seq: u64) {
        self.exec("sequence.open", json!({"item": seq}));
        self.frames(3);
    }
}

#[test]
fn each_sequence_tab_keeps_its_own_zoom_scroll_and_track_heights() {
    let mut d = Driver::new();
    let main = d.active();
    d.ok("ui.set", json!({"timeline": {"pps": 333.0, "scroll": 4.5, "videoTrackHeight": 96.0}}));
    d.frames(3);
    let left_main = d.view();
    // a sequence shown for the first time is fitted, at the track height last used
    let other = d.new_sequence("Other");
    let fitted = d.view();
    assert!(fitted.0 != left_main.0 && fitted.2 == left_main.2, "{fitted:?} against {left_main:?}");
    d.ok("ui.set", json!({"timeline": {"pps": 20.0, "scroll": 1.0, "videoTrackHeight": 30.0}}));
    d.frames(3);
    let left_other = d.view();
    assert!(left_other != left_main);
    // back and forth by clicking the tabs: each comes back as it was left
    d.click(&format!("timeline.tab.{main}"));
    assert_eq!(d.view(), left_main);
    d.click(&format!("timeline.tab.{other}"));
    assert_eq!(d.view(), left_other);
    // the session holds both (it is what a saved project keeps)
    let views = d.app().session.state.timeline_views.clone();
    assert_eq!((views[&ItemId(main)].pps, views[&ItemId(other)].pps), (left_main.0, left_other.0));
    // closing the shown tab shows the other one with its view
    d.click(&format!("timeline.tab.{other}.close"));
    assert_eq!((d.active(), d.view()), (main, left_main));
    // a view changed in the session (a command, the control channel) is taken over by the panel
    d.app().session.state.timeline_views.get_mut(&ItemId(main)).unwrap().pps = 55.0;
    d.frames(2);
    assert_eq!(d.view().0, 55.0);
}

#[test]
fn a_right_click_on_a_tab_shows_it_and_opens_its_menu() {
    let mut d = Driver::new();
    let main = d.active();
    let (b, c) = (d.new_sequence("B"), d.new_sequence("C"));
    assert_eq!((d.open(), d.active()), (vec![main, b, c], c));
    // Premiere: a right-click on a tab that is not shown shows it and opens the panel menu
    d.ok("ui.click", json!({"id": format!("timeline.tab.{b}"), "button": "right"}));
    d.frames(3);
    assert_eq!(d.active(), b);
    assert!(d.has("panel.menu.Timeline.close") && d.has("panel.menu.Timeline.closeOthers") && d.has("panel.menu.Timeline.revealSequence"));
    d.snapshot("timeline-tab-menu");
    d.click("panel.menu.Timeline.closeOthers");
    assert_eq!((d.open(), d.active()), (vec![b], b));
    assert!(!d.has("panel.menu.Timeline.closeOthers"), "the menu closes");
    // Close Panel from the menu closes the tab it was opened on
    d.show(main);
    d.ok("ui.click", json!({"id": format!("timeline.tab.{b}"), "button": "right"}));
    d.frames(3);
    d.click("panel.menu.Timeline.close");
    assert_eq!((d.open(), d.active()), (vec![main], main));
}

#[test]
fn a_tab_dragged_past_its_neighbours_changes_places_with_them() {
    let mut d = Driver::new();
    let main = d.active();
    let (b, c) = (d.new_sequence("B"), d.new_sequence("C"));
    // the last tab to the left end
    d.ok("ui.drag", json!({"from": {"id": format!("timeline.tab.{c}")}, "to": {"id": format!("timeline.tab.{main}"), "fx": 0.1}, "steps": 12}));
    d.frames(4);
    assert_eq!(d.open(), [c, main, b]);
    assert_eq!(d.active(), c, "the dragged tab is the one shown");
    // and one place to the right again
    d.ok("ui.drag", json!({"from": {"id": format!("timeline.tab.{c}")}, "to": {"id": format!("timeline.tab.{main}"), "fx": 0.9}, "steps": 12}));
    d.frames(4);
    assert_eq!(d.open(), [main, c, b]);
    assert_eq!(d.active(), c, "the dragged tab is the one shown");
    // the first tab past the last one goes to the end
    d.ok("ui.drag", json!({"from": {"id": format!("timeline.tab.{main}")}, "to": {"id": format!("timeline.tab.{b}"), "fx": 0.9}, "steps": 12}));
    d.frames(4);
    assert_eq!(d.open(), [c, b, main]);
    assert_eq!(d.active(), main, "the dragged tab is the one shown");
    // a click moves nothing
    d.click(&format!("timeline.tab.{b}"));
    assert_eq!((d.open(), d.active()), (vec![c, b, main], b));
}

#[test]
fn a_reopened_project_shows_its_tabs_as_they_were_left() {
    let dir = std::env::temp_dir().join(format!("filmcraft-tabs-ui-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("tabs.fcproj").to_string_lossy().to_string();

    let mut d = Driver::new();
    let main = d.active();
    d.ok("ui.set", json!({"timeline": {"pps": 250.0, "scroll": 2.0, "videoTrackHeight": 80.0}}));
    d.frames(3);
    let left_main = d.view();
    let other = d.new_sequence("Other");
    d.ok("ui.set", json!({"timeline": {"pps": 15.0, "scroll": 0.5}}));
    d.frames(3);
    let left_other = d.view();
    d.exec("sequence.moveTab", json!({"item": other, "index": 0}));
    d.exec("file.saveAs", json!({"path": path}));

    // another window of the app opens the file
    let mut e = Driver::new();
    e.ok("ui.set", json!({"timeline": {"pps": 77.0, "scroll": 9.0}}));
    e.frames(3);
    e.exec("file.open", json!({"path": path}));
    e.frames(3);
    assert_eq!((e.open(), e.active()), (vec![other, main], other));
    assert_eq!(e.view(), left_other);
    e.click(&format!("timeline.tab.{main}"));
    assert_eq!(e.view(), left_main);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Two visible timelines (stacked): switching focus routes Program & active sequence, `ui.set`
/// resolves `timeline2.sequence` before focusing, `sequence.open` updates the focused pane, and
/// dragging clips from Timeline to Timeline2 previews, overwrites, inserts, rejects locked tracks,
/// and falls back to a same-pane move if released back over the source pane.
#[test]
fn second_timeline_focus_sequence_open_and_cross_sequence_clip_drag() {
    use filmcraft_project::ClipId;
    use filmcraft_ui_egui::dock::{LayoutExt as _, PanelKind};

    let mut d = <Driver as Launch>::open(demo_session(), with_snapshots(builder().with_size(egui::vec2(1600.0, 1100.0))));
    let seq1 = d.active();
    let rate = d.app().session.sequence_rate();
    // Prepare two adjacent clips with a transition on seq1 V1 + linked audio on A1.
    let (v0, v1, cut_t) = {
        let q = d.app().session.project.sequence(ItemId(seq1)).unwrap();
        let c0 = &q.video_tracks[0].items[0];
        let c1 = &q.video_tracks[0].items[1];
        (c0.id, c1.id, c0.end().0)
    };
    d.exec("playhead.set", json!({"time": cut_t}));
    d.exec("sequence.applyVideoTransition", json!({"clip": v0.0, "effect": "cross_dissolve", "edge": "out"}));
    d.exec("playhead.set", json!({"time": rate.tick_of(24).0}));

    // Create seq2 with an existing clip on V1, and seq3 for `ui.set` / `sequence.open` checks.
    let seq2 = d.new_sequence("Assembly");
    let media_item = d.app().session.project.items.values().find(|i| i.has_video() && i.as_media().is_some()).map(|i| i.id).unwrap();
    let existing_id = ClipId(
        d.exec("timeline.place", json!({"item": media_item.0, "time": rate.tick_of(24).0, "duration": rate.tick_of(48).0}))["clips"][0].as_u64().unwrap(),
    );
    let existing_start0 = d.app().session.project.sequence(ItemId(seq2)).unwrap().find_item(existing_id).unwrap().1.start;
    d.exec("playhead.set", json!({"time": rate.tick_of(72).0}));
    let seq3 = d.new_sequence("Extra");

    // Open Second Timeline, pin seq1 in Timeline and seq2 in Timeline2.
    d.ok("ui.panel.show", json!({"panel": "Timeline2"}));
    d.frames(3);
    assert!(d.app().ui.dock.is_visible(PanelKind::Timeline2));

    // `ui.set` with both `focused: "Timeline2"` and `timeline2.sequence: seq3` must activate seq3 directly.
    d.ok("ui.set", json!({"focused": "Timeline2", "timeline": {"sequence": seq1}, "timeline2": {"sequence": seq3}}));
    d.frames(3);
    assert_eq!(d.app().ui.focused, PanelKind::Timeline2);
    assert_eq!(d.active(), seq3, "ui.set resolved timeline2.sequence before activating Timeline2");

    // `sequence.open` while both timelines are visible updates the focused pane instead of being hidden.
    d.exec("sequence.open", json!({"item": seq2}));
    d.frames(3);
    assert_eq!(d.active(), seq2);
    assert_eq!(d.app().timeline_pane_sequence(PanelKind::Timeline2), Some(ItemId(seq2)), "sequence.open updated focused Timeline2");
    assert_eq!(d.app().timeline_pane_sequence(PanelKind::Timeline), Some(ItemId(seq1)), "Timeline kept seq1");

    // Switching focus back and forth routes Program/active_sequence and preserves per-sequence playheads.
    d.ok("ui.set", json!({"focused": "Timeline"}));
    d.frames(3);
    assert_eq!(d.active(), seq1);
    assert_eq!(d.app().session.playhead(), rate.tick_of(24));
    d.ok("ui.set", json!({"focused": "Timeline2"}));
    d.frames(3);
    assert_eq!(d.active(), seq2);
    assert_eq!(d.app().session.playhead(), rate.tick_of(72));

    // Prepare cross-sequence drag from Timeline (v0 + v1) onto Timeline2 V1.
    d.ok("ui.set", json!({"focused": "Timeline"}));
    d.exec("timeline.select", json!({"clips": [v0.0, v1.0]}));
    d.frames(3);
    let src_before = d.app().session.project.sequence(ItemId(seq1)).unwrap().clone();
    let dst_before = d.app().session.project.sequence(ItemId(seq2)).unwrap().clone();

    let v0_r = d.rect(&format!("timeline.clip.{}", v0.0)).expect("v0 rect in Timeline");
    let from = egui::pos2((v0_r[0] + v0_r[2] * 0.5) as f32, (v0_r[1] + v0_r[3] * 0.5) as f32);
    let dst_v1_id = d.app().session.project.sequence(ItemId(seq2)).unwrap().video_tracks[0].id;
    let tl2_v1_row = d.app().tl2.rows.iter().find(|r| r.track.0 == dst_v1_id.0).expect("Timeline2 V1 row").clone();
    // Land directly over `existing_id` (at time 0) so overwrite vs Cmd-insert are clearly distinguished.
    let to = egui::pos2(tl2_v1_row.lane_left + 12.0, tl2_v1_row.visible.center().y);

    // 1. Overwrite drag with mid-drag hover preview check (1 press + 8 move steps = 9 passes).
    d.ok("ui.drag", json!({"from": {"x": from.x, "y": from.y}, "to": {"x": to.x, "y": to.y}, "steps": 8, "hold": true}));
    d.frames(12);
    assert!(d.has(&format!("timeline2.crossDropPreview.{}", v0.0)), "hover preview appeared on Timeline2");
    d.ok("ui.release", json!({"button": "left", "x": to.x, "y": to.y}));
    d.frames(4);
    assert_eq!(*d.app().session.project.sequence(ItemId(seq1)).unwrap(), src_before, "source sequence untouched");
    {
        let status = d.app().ui.status.clone();
        let last_undo = d.app().session.history.undo.last().map(|u| u.0.clone());
        let dst = d.app().session.project.sequence(ItemId(seq2)).unwrap();
        assert!(
            dst.video_tracks[0].items.len() >= 2,
            "copied clips landed on seq2 V1 (v_len={}, a_len={}, unchanged={}, last_undo={last_undo:?}, status={status:?})",
            dst.video_tracks[0].items.len(),
            dst.audio_tracks[0].items.len(),
            *dst == dst_before,
        );
        assert!(dst.find_item(existing_id).is_none(), "default overwrite drop replaced the covered existing clip");
        assert!(!dst.video_tracks[0].transitions.is_empty(), "internal transition preserved");
        assert_eq!(dst.audio_tracks[0].items.len(), 2, "linked audio partners copied");
    }
    d.exec("edit.undo", json!({}));
    assert_eq!(*d.app().session.project.sequence(ItemId(seq2)).unwrap(), dst_before, "one undo restores destination");

    // 2. Cmd-drag (insert): ripples existing clip right instead of overwriting.
    d.ok("ui.set", json!({"focused": "Timeline"}));
    d.exec("timeline.select", json!({"clips": [v0.0, v1.0]}));
    d.frames(3);
    d.ok("ui.drag", json!({"from": {"x": from.x, "y": from.y}, "to": {"x": to.x, "y": to.y}, "steps": 8, "modifiers": {"command": true}}));
    d.frames(14);
    assert_eq!(*d.app().session.project.sequence(ItemId(seq1)).unwrap(), src_before, "source untouched on Cmd-drop");
    {
        let dst = d.app().session.project.sequence(ItemId(seq2)).unwrap();
        let (_, moved_existing) = dst.find_item(existing_id).expect("existing clip survived Cmd-insert");
        assert!(moved_existing.start > existing_start0, "Cmd-drop rippled existing clip right");
    }
    d.exec("edit.undo", json!({}));
    assert_eq!(*d.app().session.project.sequence(ItemId(seq2)).unwrap(), dst_before, "one undo restores Cmd-insert");

    // 3. Locked destination track rejects cross-sequence drop with zero project/history mutation.
    let dst_v1_track = d.app().session.project.sequence(ItemId(seq2)).unwrap().video_tracks[0].id;
    d.ok("ui.set", json!({"focused": "Timeline2"}));
    d.exec("timeline.setTrack", json!({"track": dst_v1_track.0, "locked": true}));
    d.ok("ui.set", json!({"focused": "Timeline"}));
    d.exec("timeline.select", json!({"clips": [v0.0, v1.0]}));
    d.frames(3);
    let proj_locked = d.app().session.project.clone();
    let undo_locked = d.app().session.history.undo.len();
    d.ok("ui.drag", json!({"from": {"x": from.x, "y": from.y}, "to": {"x": to.x, "y": to.y}, "steps": 8, "hold": true}));
    d.frames(12);
    assert!(!d.has(&format!("timeline2.crossDropPreview.{}", v0.0)) && d.has("timeline2.crossDropRejected"), "locked destination shows rejected indicator");
    d.ok("ui.release", json!({"button": "left", "x": to.x, "y": to.y}));
    d.frames(4);
    assert_eq!(*d.app().session.project, *proj_locked, "locked drop mutates nothing");
    assert_eq!(d.app().session.history.undo.len(), undo_locked, "locked drop adds no undo step");

    // 4. Hovering over Timeline2 then returning back to Timeline before release resolves as a
    // same-pane move rather than committing to Timeline2.
    d.ok("ui.set", json!({"focused": "Timeline2"}));
    d.exec("timeline.setTrack", json!({"track": dst_v1_track.0, "locked": false}));
    d.ok("ui.set", json!({"focused": "Timeline"}));
    d.exec("timeline.select", json!({"clips": [v1.0]}));
    d.frames(3);
    let dst_before_return = d.app().session.project.sequence(ItemId(seq2)).unwrap().clone();
    let v1_start0 = d.app().session.project.sequence(ItemId(seq1)).unwrap().find_item(v1).unwrap().1.start;
    let v1_r = d.rect(&format!("timeline.clip.{}", v1.0)).unwrap();
    let f1 = egui::pos2((v1_r[0] + v1_r[2] * 0.5) as f32, (v1_r[1] + v1_r[3] * 0.5) as f32);
    let back = egui::pos2(f1.x + 30.0, f1.y);
    d.ok("ui.drag", json!({"from": {"x": f1.x, "y": f1.y}, "to": {"x": to.x, "y": to.y}, "steps": 6, "hold": true}));
    d.frames(10);
    d.ok("ui.move", json!({"x": back.x, "y": back.y}));
    d.frames(2);
    d.ok("ui.release", json!({"button": "left", "x": back.x, "y": back.y}));
    d.frames(4);
    let v1_start1 = d.app().session.project.sequence(ItemId(seq1)).unwrap().find_item(v1).unwrap().1.start;
    assert!(v1_start1 > v1_start0, "returning over source resolved same-pane move: {v1_start0:?} -> {v1_start1:?}");
    assert_eq!(*d.app().session.project.sequence(ItemId(seq2)).unwrap(), dst_before_return, "seq2 untouched after returning over source");
}

#[test]
fn dragging_a_sequence_tab_downward_splits_second_timeline() {
    use filmcraft_ui_egui::dock::{LayoutExt as _, PanelKind};
    let mut d = Driver::new();
    let seq1 = d.active();
    let seq2 = d.new_sequence("Selects");
    // Focus seq1 first, then drag seq2's tab down onto the bottom half of the Timeline.
    d.click(&format!("timeline.tab.{seq1}"));
    d.frames(3);
    assert!(!d.app().ui.dock.contains(&PanelKind::Timeline2));

    let tab = d.rect(&format!("timeline.tab.{seq2}")).unwrap();
    let tl = d.rect("panel.Timeline").unwrap();
    let from_x = tab[0] + tab[2] * 0.5;
    let from_y = tab[1] + tab[3] * 0.5;
    let to_x = tl[0] + tl[2] * 0.5;
    let to_y = tl[1] + tl[3] * 0.80;
    d.ok("ui.drag", json!({"from": {"x": from_x, "y": from_y}, "to": {"x": to_x, "y": to_y}, "steps": 10}));
    d.frames(5);

    assert!(d.app().ui.dock.is_visible(PanelKind::Timeline2), "Second Timeline should open on drop");
    assert_eq!(d.app().ui.timeline1_sequence, Some(seq1), "Timeline 1 should keep the original sequence");
    assert_eq!(d.app().ui.timeline2_sequence, Some(seq2), "Timeline 2 should show the dragged sequence");

    // Dragging a third sequence tab from Timeline2's strip must NOT overwrite Timeline 1's sequence.
    let seq3 = d.new_sequence("Assembly");
    d.click(&format!("timeline.tab.{seq1}"));
    d.click(&format!("timeline2.tab.{seq2}"));
    d.frames(3);
    let tab3 = d.rect(&format!("timeline2.tab.{seq3}")).unwrap();
    d.ok(
        "ui.drag",
        json!({"from": {"x": tab3[0] + tab3[2] * 0.5, "y": tab3[1] + tab3[3] * 0.5}, "to": {"x": tab3[0] + tab3[2] * 0.5, "y": tab3[1] + 120.0}, "steps": 8}),
    );
    d.frames(4);
    assert_eq!(d.app().ui.timeline2_sequence, Some(seq3), "Timeline 2 switched to dragged third sequence");
    assert_eq!(d.app().ui.timeline1_sequence, Some(seq1), "Timeline 1 sequence untouched when dragging from Timeline2");
}
