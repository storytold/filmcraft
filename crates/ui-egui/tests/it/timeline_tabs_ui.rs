//! Headless UI tests of the Timeline's sequence tabs: every sequence keeps its own zoom, scroll
//! and track heights; a right-click on a tab opens its menu; tabs are reordered by dragging; tabs
//! that do not fit are in a list; a project reopens with its tabs. Premiere's behaviour was
//! observed in Premiere Pro 26.5.2.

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
    fn view(&mut self) -> (f64, f64, f32) {
        let v = &self.app().ui.timeline;
        (v.target_pps, v.target_scroll, v.video_track_h)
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
    assert_eq!(d.view(), (333.0, 4.5, 96.0));
    // a sequence shown for the first time is fitted, at the default track height
    let other = d.new_sequence("Other");
    let fitted = d.view();
    assert!(fitted.0 != 333.0 && fitted.1 == 0.0 && fitted.2 == 60.0, "{fitted:?}");
    d.ok("ui.set", json!({"timeline": {"pps": 20.0, "scroll": 1.0, "videoTrackHeight": 30.0}}));
    d.frames(3);
    // back and forth by clicking the tabs: each comes back as it was left
    d.click(&format!("timeline.tab.{main}"));
    assert_eq!(d.view(), (333.0, 4.5, 96.0));
    d.click(&format!("timeline.tab.{other}"));
    assert_eq!(d.view(), (20.0, 1.0, 30.0));
    // the session holds both (it is what a saved project keeps)
    let views = d.app().session.state.timeline_views.clone();
    assert_eq!((views[&ItemId(main)].pps, views[&ItemId(other)].pps), (333.0, 20.0));
    // closing the shown tab shows the other one with its view
    d.click(&format!("timeline.tab.{other}.close"));
    assert_eq!((d.active(), d.view()), (main, (333.0, 4.5, 96.0)));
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
    // the menu goes away on a click elsewhere, and on Escape
    d.show(main);
    d.ok("ui.click", json!({"id": format!("timeline.tab.{b}"), "button": "right"}));
    d.frames(3);
    assert!(d.has("panel.menu.Timeline.close"));
    d.click("panel.Program");
    assert!(!d.has("panel.menu.Timeline.close"), "a click elsewhere closes the menu");
    d.ok("ui.click", json!({"id": format!("timeline.tab.{main}"), "button": "right"}));
    d.frames(3);
    assert!(d.has("panel.menu.Timeline.close"));
    d.ok("ui.key", json!({"key": "Escape"}));
    d.frames(3);
    assert!(!d.has("panel.menu.Timeline.close"), "Escape closes the menu");
    // a right-click on another tab while the menu is open moves the menu to that tab
    d.ok("ui.click", json!({"id": format!("timeline.tab.{b}"), "button": "right"}));
    d.frames(3);
    d.ok("ui.click", json!({"id": format!("timeline.tab.{main}"), "button": "right"}));
    d.frames(3);
    assert!(d.has("panel.menu.Timeline.close") && d.active() == main);
    d.click("panel.Program");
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
    // a drag that does not reach the middle of a neighbour changes nothing; neither does a click
    let r = d.rect(&format!("timeline.tab.{c}")).unwrap();
    d.ok("ui.drag", json!({"from": {"x": r[0] + 20.0, "y": r[1] + r[3] / 2.0}, "to": {"x": r[0] + 30.0, "y": r[1] + r[3] / 2.0}, "steps": 4}));
    d.frames(4);
    d.click(&format!("timeline.tab.{b}"));
    assert_eq!((d.open(), d.active()), (vec![main, c, b], b));
}

#[test]
fn tabs_that_do_not_fit_are_reached_through_a_list() {
    let mut d = Driver::new();
    let main = d.active();
    assert!(!d.has("timeline.tabs.more"), "no list while every tab fits");
    let mut last = main;
    for i in 0..24 {
        last = d.new_sequence(&format!("A sequence with a long name {i:02}"));
    }
    // the shown tab is always in the strip; the first one no longer fits
    assert!(d.has(&format!("timeline.tab.{last}")) && !d.has(&format!("timeline.tab.{main}")));
    let strip = d.rect("panel.Timeline").unwrap();
    let tab = d.rect(&format!("timeline.tab.{last}")).unwrap();
    assert!(tab[0] >= strip[0] && tab[0] + tab[2] <= strip[0] + strip[2], "the shown tab is inside the panel: {tab:?} in {strip:?}");
    // the list has every open sequence; picking one shows it, and its tab
    d.click("timeline.tabs.more");
    assert!(d.has(&format!("timeline.tabs.list.{last}")));
    d.snapshot("timeline-tab-list");
    d.click(&format!("timeline.tabs.list.{main}"));
    assert_eq!(d.active(), main);
    assert!(d.has(&format!("timeline.tab.{main}")) && !d.has(&format!("timeline.tab.{last}")));
    assert!(!d.has(&format!("timeline.tabs.list.{main}")), "the list closes");
    // it also closes on a click elsewhere
    d.click("timeline.tabs.more");
    assert!(d.has(&format!("timeline.tabs.list.{last}")));
    d.click("panel.Program");
    assert!(!d.has(&format!("timeline.tabs.list.{last}")));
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
    let other = d.new_sequence("Other");
    d.ok("ui.set", json!({"timeline": {"pps": 15.0, "scroll": 0.5}}));
    d.frames(3);
    d.exec("sequence.moveTab", json!({"item": other, "index": 0}));
    d.exec("file.saveAs", json!({"path": path}));

    // another window of the app opens the file
    let mut e = Driver::new();
    e.ok("ui.set", json!({"timeline": {"pps": 77.0, "scroll": 9.0}}));
    e.frames(3);
    e.exec("file.open", json!({"path": path}));
    e.frames(3);
    assert_eq!((e.open(), e.active()), (vec![other, main], other));
    assert_eq!(e.view(), (15.0, 0.5, 60.0));
    e.click(&format!("timeline.tab.{main}"));
    assert_eq!(e.view(), (250.0, 2.0, 80.0));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Drag from `from` to `to` with `mods`, inspecting mid-drag hover preview on `Timeline2` before releasing.
fn drag_with_preview(d: &mut Driver, preview_clip: u64, from: egui::Pos2, to: egui::Pos2, mods: egui::Modifiers) -> (Option<egui::Rect>, bool) {
    d.harness.input_mut().events.push(egui::Event::ModifiersChanged(mods));
    d.harness.input_mut().events.push(egui::Event::PointerMoved(from));
    d.frames(1);
    d.harness.input_mut().events.push(egui::Event::PointerButton { pos: from, button: egui::PointerButton::Primary, pressed: true, modifiers: mods });
    d.frames(1);
    for step in 1..=8 {
        let p = from.lerp(to, step as f32 / 8.0);
        d.harness.input_mut().events.push(egui::Event::ModifiersChanged(mods));
        d.harness.input_mut().events.push(egui::Event::PointerMoved(p));
        d.frames(1);
    }
    d.frames(2);
    let prev_rect = d
        .app()
        .auto
        .find(&format!("timeline2.crossDropPreview.{preview_clip}"))
        .map(|e| egui::Rect::from_min_size(egui::pos2(e.rect[0], e.rect[1]), egui::vec2(e.rect[2], e.rect[3])));
    let rejected = d.app().auto.find("timeline2.crossDropRejected").is_some();
    d.harness.input_mut().events.push(egui::Event::ModifiersChanged(mods));
    d.harness.input_mut().events.push(egui::Event::PointerButton { pos: to, button: egui::PointerButton::Primary, pressed: false, modifiers: mods });
    d.frames(4);
    d.harness.input_mut().events.push(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
    d.frames(1);
    (prev_rect, rejected)
}

fn assert_focus_switching(d: &mut Driver, seq1: u64, seq2: u64) {
    use filmcraft_ui_egui::dock::PanelKind;
    let rate = d.app().session.sequence_rate();

    d.ok("ui.set", json!({"focused": "Timeline"}));
    d.frames(3);
    assert_eq!(d.app().ui.focused, PanelKind::Timeline);
    assert_eq!(d.active(), seq1);
    assert_eq!(d.app().session.playhead(), rate.tick_of(24));
    let tc1 = d.app().auto.find("timeline.timecode").unwrap().label.clone();
    let tc2 = d.app().auto.find("timeline2.timecode").unwrap().label.clone();
    assert_ne!(tc1, tc2, "each timeline shows its own playhead timecode: {tc1} vs {tc2}");

    d.ok("ui.set", json!({"focused": "Timeline2"}));
    d.frames(3);
    assert_eq!(d.app().ui.focused, PanelKind::Timeline2);
    assert_eq!(d.active(), seq2, "Program/active_sequence follows Timeline2 focus");
    assert_eq!(d.app().session.playhead(), rate.tick_of(72));
    assert_eq!(d.app().auto.find("timeline.timecode").unwrap().label, tc1, "Timeline keeps seq1 playhead");
    assert_eq!(d.app().auto.find("timeline2.timecode").unwrap().label, tc2, "Timeline2 keeps seq2 playhead");

    d.ok("ui.set", json!({"focused": "Timeline"}));
    d.frames(3);
    assert_eq!(d.active(), seq1, "switching focus back routes Program to seq1");
    assert_eq!(d.app().session.playhead(), rate.tick_of(24));
}

fn assert_overwrite_landing(d: &mut Driver, seq2: u64, existing_id: filmcraft_project::ClipId, prev_r: egui::Rect) {
    let app = d.app();
    let dst = app.session.project.sequence(ItemId(seq2)).unwrap();
    let v1_items = &dst.video_tracks[0].items;
    assert!(v1_items.len() >= 2, "copied clips landed on seq2 V1");
    let landed_v0 = &v1_items[0];
    let landed_v1 = &v1_items[1];
    assert!(dst.video_tracks[0].transitions.iter().any(|t| t.from == Some(landed_v0.id) && t.to == Some(landed_v1.id)), "internal transition preserved");
    let landed_x = app.tl2.layout.as_ref().unwrap().x_of(landed_v0.start);
    assert!((landed_x - prev_r.min.x).abs() <= 2.0, "preview ({}) and landing ({landed_x}) agree", prev_r.min.x);
    assert_eq!(dst.audio_tracks[0].items.len(), 2, "linked audio partners landed on A1");
    assert_eq!(landed_v0.link, dst.audio_tracks[0].items[0].link, "links preserved");
    assert!(dst.find_item(existing_id).is_none_or(|(_, it)| it.start < landed_v1.end()), "plain drop overwrote instead of inserting");
}

/// Task 8: Two visible timelines (stacked), switching focus routes Program & playhead/timecode
/// cleanly; dragging 2 linked clips with 1 transition between panels shows an exact hover preview,
/// leaves source identical, supports plain overwrite & Cmd-insert, undoes in 1 step, rejects a
/// locked destination track with zero mutation, and preserves same-panel moves.
#[test]
fn two_timelines_copy_between_sequences() {
    use filmcraft_project::ClipId;

    let mut d = <Driver as Launch>::open(demo_session(), builder().with_size(egui::vec2(1600.0, 1200.0)));
    let seq1 = d.active();
    let rate = d.app().session.sequence_rate();
    let (v0, v1, cut_t, v_item) = {
        let q = d.app().session.active_sequence().unwrap();
        let a = &q.video_tracks[0].items[0];
        let b = &q.video_tracks[0].items[1];
        (a.id, b.id, a.end().0, a.item)
    };
    // Add an internal cross_dissolve between v0 and v1 on seq1.
    d.exec("playhead.set", json!({"time": cut_t}));
    d.exec("sequence.applyVideoTransition", json!({"clip": v0.0, "effect": "cross_dissolve", "edge": "out"}));

    // Create seq2 ("Dest") with an existing clip at frame 60..108 so overwrite vs insert differs.
    let seq2 = d.exec("file.newSequence", json!({"name": "Dest", "video": 2, "audio": 2}))["sequence"].as_u64().unwrap();
    let existing_id = ClipId(
        d.exec("timeline.place", json!({"item": v_item.0, "track": "V1", "audio": false, "frame": 60, "duration": rate.tick_of(48).0}))["clips"][0]
            .as_u64()
            .unwrap(),
    );
    let existing_start0 = d.app().session.project.sequence(ItemId(seq2)).unwrap().find_item(existing_id).unwrap().1.start;

    // Set distinct playheads on seq1 (frame 24) and seq2 (frame 72).
    d.exec("playhead.set", json!({"frame": 72}));
    d.exec("sequence.open", json!({"item": seq1}));
    d.exec("playhead.set", json!({"frame": 24}));

    // Open Second Timeline stacked below primary Timeline, showing seq1 (top) and seq2 (bottom).
    d.ok("ui.panel.show", json!({"panel": "Timeline2"}));
    d.ok(
        "ui.set",
        json!({
            "timeline": {"pps": 60.0, "scroll": 0.0, "videoTrackHeight": 40.0, "audioTrackHeight": 36.0},
            "timeline2": {"sequence": seq2, "pps": 60.0, "scroll": 0.0, "videoTrackHeight": 40.0, "audioTrackHeight": 36.0}
        }),
    );
    d.frames(4);

    // 1. Switch focus twice and verify Program / active_sequence and each view's playhead/timecode.
    assert_focus_switching(&mut d, seq1, seq2);

    // Select both linked clips (v0, v1 + their linked audio) in seq1.
    d.exec("timeline.select", json!({"clips": [v0.0, v1.0]}));
    d.frames(3);
    assert_eq!(d.app().session.state.selection.len(), 4, "2 video + 2 linked audio selected");
    let src_before = d.app().session.project.sequence(ItemId(seq1)).unwrap().clone();
    let dst_before = d.app().session.project.sequence(ItemId(seq2)).unwrap().clone();

    let v0_rect = d.rect(&format!("timeline.clip.{}", v0.0)).unwrap();
    let from = egui::pos2((v0_rect[0] + v0_rect[2] * 0.5) as f32, (v0_rect[1] + v0_rect[3] * 0.5) as f32);
    // Drop onto Timeline2's V1 row at x covering existing clip (frame 60).
    let dst_existing_rect = d.rect(&format!("timeline2.clip.{}", existing_id.0)).unwrap();
    let to = egui::pos2((dst_existing_rect[0] + 10.0) as f32, (dst_existing_rect[1] + dst_existing_rect[3] * 0.5) as f32);

    // 2. Plain drag (overwrite): source identical, preview agrees with landing, transition & links preserved, 1 undo restores.
    let (prev_r, rejected) = drag_with_preview(&mut d, v0.0, from, to, egui::Modifiers::NONE);
    assert!(!rejected, "unlocked V1 accepts drop");
    let prev_r = prev_r.expect("hover preview appeared over Timeline2");
    assert_eq!(*d.app().session.project.sequence(ItemId(seq1)).unwrap(), src_before, "source sequence is identical");
    assert_overwrite_landing(&mut d, seq2, existing_id, prev_r);
    d.exec("edit.undo", json!({}));
    assert_eq!(*d.app().session.project.sequence(ItemId(seq2)).unwrap(), dst_before, "one undo restores destination");

    // 3. Cmd-drag (insert): ripples existing clip right instead of overwriting, 1 undo restores.
    d.ok("ui.set", json!({"focused": "Timeline"}));
    d.exec("timeline.select", json!({"clips": [v0.0, v1.0]}));
    d.frames(3);
    let (prev_ins, rej_ins) = drag_with_preview(&mut d, v0.0, from, to, egui::Modifiers::COMMAND);
    assert!(!rej_ins && prev_ins.is_some());
    assert_eq!(*d.app().session.project.sequence(ItemId(seq1)).unwrap(), src_before, "source untouched on Cmd-drop");
    {
        let dst = d.app().session.project.sequence(ItemId(seq2)).unwrap();
        let (_, moved_existing) = dst.find_item(existing_id).expect("existing clip survived Cmd-insert");
        assert!(moved_existing.start > existing_start0, "Cmd-drop inserted and rippled existing clip right");
    }
    d.exec("edit.undo", json!({}));
    assert_eq!(*d.app().session.project.sequence(ItemId(seq2)).unwrap(), dst_before, "one undo restores Cmd-insert");

    // 4. Locked destination track rejects cross-sequence drop with zero project/history mutation.
    let dst_v1_track = d.app().session.project.sequence(ItemId(seq2)).unwrap().video_tracks[0].id;
    d.ok("ui.set", json!({"focused": "Timeline2"}));
    d.exec("timeline.setTrack", json!({"track": dst_v1_track.0, "locked": true}));
    d.ok("ui.set", json!({"focused": "Timeline"}));
    d.exec("timeline.select", json!({"clips": [v0.0, v1.0]}));
    d.frames(3);
    let proj_locked = d.app().session.project.clone();
    let undo_locked = d.app().session.history.undo.len();
    let (prev_locked, rej_locked) = drag_with_preview(&mut d, v0.0, from, to, egui::Modifiers::NONE);
    assert!(prev_locked.is_none() && rej_locked, "locked destination shows rejected preview");
    assert_eq!(*d.app().session.project, *proj_locked, "locked drop mutates nothing");
    assert_eq!(d.app().session.history.undo.len(), undo_locked, "locked drop adds no undo step");

    // 5. Same-panel move still works inside Timeline without touching Timeline2.
    let dst_after_lock = d.app().session.project.sequence(ItemId(seq2)).unwrap().clone();
    d.exec("timeline.select", json!({"clips": [v1.0]}));
    d.frames(2);
    let v1_start0 = d.app().session.project.sequence(ItemId(seq1)).unwrap().find_item(v1).unwrap().1.start;
    let v1_r = d.rect(&format!("timeline.clip.{}", v1.0)).unwrap();
    let f1 = egui::pos2((v1_r[0] + v1_r[2] * 0.5) as f32, (v1_r[1] + v1_r[3] * 0.5) as f32);
    let t1 = egui::pos2(f1.x + 30.0, f1.y);
    d.ok("ui.drag", json!({"from": {"x": f1.x, "y": f1.y}, "to": {"x": t1.x, "y": t1.y}, "steps": 6}));
    d.frames(3);
    let v1_start1 = d.app().session.project.sequence(ItemId(seq1)).unwrap().find_item(v1).unwrap().1.start;
    assert!(v1_start1 > v1_start0, "same-panel move shifted clip right: {v1_start0:?} -> {v1_start1:?}");
    assert_eq!(*d.app().session.project.sequence(ItemId(seq2)).unwrap(), dst_after_lock, "same-panel move left seq2 untouched");
}

#[test]
fn dragging_a_sequence_tab_downward_splits_second_timeline() {
    use filmcraft_ui_egui::dock::LayoutExt as _;
    let mut d = Driver::new();
    let seq1 = d.active();
    let seq2 = d.new_sequence("Selects");
    // Focus seq1 first, then drag seq2's tab down onto the bottom half of the Timeline.
    d.click(&format!("timeline.tab.{seq1}"));
    d.frames(3);
    assert!(!d.app().ui.dock.contains(&filmcraft_ui_egui::dock::PanelKind::Timeline2));

    let tab = d.rect(&format!("timeline.tab.{seq2}")).unwrap();
    let tl = d.rect("panel.Timeline").unwrap();
    let from_x = tab[0] + tab[2] * 0.5;
    let from_y = tab[1] + tab[3] * 0.5;
    let to_x = tl[0] + tl[2] * 0.5;
    let to_y = tl[1] + tl[3] * 0.80;
    d.ok("ui.drag", json!({"from": {"x": from_x, "y": from_y}, "to": {"x": to_x, "y": to_y}, "steps": 10}));
    d.frames(5);

    assert!(d.app().ui.dock.is_visible(filmcraft_ui_egui::dock::PanelKind::Timeline2), "Second Timeline should open on drop");
    assert_eq!(d.app().ui.timeline1_sequence, Some(seq1), "Timeline 1 should keep the original sequence");
    assert_eq!(d.app().ui.timeline2_sequence, Some(seq2), "Timeline 2 should show the dragged sequence");
}
