//! Headless UI test of gaps in the Timeline (#648, #668): clicking empty time between two clips
//! selects the gap (drawn as a light block), and Delete, Backspace or the gap's right-click menu
//! (Ripple Delete) closes it, as in Premiere Pro. The real `FilmcraftApp` under `egui_kittest`,
//! driven over the control channel.

use std::sync::mpsc::channel;

use crate::support::{Drive, demo_session, driver, start};
use filmcraft_engine::project::ClipId;
use filmcraft_ui_egui::FilmcraftApp;
use serde_json::{Value, json};

driver!(Driver);

impl Driver {
    /// A sequence with two 48-frame clips on V1 (and their sounds on A1) at frames 0 and 96.
    fn two_clips() -> (Self, ClipId, ClipId) {
        Self::two_clips_at(96)
    }

    /// Two 48-frame clips with linked sound, with the second beginning at `second`.
    fn two_clips_at(second: i64) -> (Self, ClipId, ClipId) {
        let mut s = demo_session();
        s.execute("file.newSequence", json!({"name": "Gaps", "video": 1, "audio": 1})).unwrap();
        let rate = s.sequence_rate();
        let item = s.project.items.values().find(|i| i.has_video() && i.has_audio() && i.as_media().is_some()).map(|i| i.id).unwrap();
        for f in [0, second] {
            s.execute("timeline.place", json!({"item": item.0, "frame": f, "sourceIn": rate.tick_of(48).0, "duration": rate.tick_of(48).0})).unwrap();
        }
        s.execute("edit.deselectAll", json!({})).unwrap();
        let v1 = &s.active_sequence().unwrap().video_tracks[0];
        let (a, b) = (v1.items[0].id, v1.items[1].id);
        let (tx, rx) = channel();
        let app = FilmcraftApp::new(s, &egui::Context::default()).with_control(rx);
        let mut builder = crate::support::harness().with_size(egui::vec2(1600.0, 980.0)).with_max_steps(10_000);
        if std::env::var_os("FILMCRAFT_UI_SHOTS").is_some() {
            builder = builder.wgpu();
        }
        let harness = builder.build_eframe(move |cc| {
            filmcraft_ui_egui::framework::install_headless(&cc.egui_ctx);
            app
        });
        let d = start(Driver { harness, tx });
        (d, a, b)
    }

    fn shot(&mut self, name: &str) {
        let Some(dir) = std::env::var_os("FILMCRAFT_UI_SHOTS").map(std::path::PathBuf::from) else { return };
        self.frames(3);
        std::fs::create_dir_all(&dir).unwrap();
        self.harness.render().unwrap().save(dir.join(format!("{name}.png"))).unwrap();
    }

    /// The value of the access node keyed `key` (its author id).
    fn node_value(&self, key: &str) -> Option<String> {
        use egui_kittest::kittest::{By, Queryable as _};
        let key = key.to_string();
        self.harness.query(By::new().predicate(move |n| n.author_id() == Some(key.as_str()))).and_then(|n| n.value())
    }

    /// The key (author id) of the access node with key focus.
    fn focused_key(&self) -> Option<String> {
        use egui_kittest::kittest::{By, NodeT as _, Queryable as _};
        self.harness.query(By::new().predicate(|n| n.is_focused())).and_then(|n| n.accesskit_node().author_id().map(str::to_owned))
    }

    fn rect(&mut self, id: &str) -> Option<[f64; 4]> {
        self.frames(2);
        let v = self.ok("ui.elements", json!({"prefix": id}));
        let e = v.as_array().unwrap().iter().find(|e| e["id"] == json!(id))?.clone();
        let r: Vec<f64> = e["rect"].as_array().unwrap().iter().map(|x| x.as_f64().unwrap()).collect();
        Some([r[0], r[1], r[2], r[3]])
    }

    /// Click (`button`: "left" or "right") in the middle of the empty time between `a` and `b`.
    fn click_between(&mut self, a: ClipId, b: ClipId, button: &str) {
        let ra = self.rect(&format!("timeline.clip.{}", a.0)).expect("the first clip is shown");
        let rb = self.rect(&format!("timeline.clip.{}", b.0)).expect("the second clip is shown");
        let (gap_l, gap_r) = (ra[0] + ra[2], rb[0]);
        assert!(gap_r > gap_l, "the gap has a visible interior: {ra:?} {rb:?}");
        self.ok("ui.click", json!({"x": (gap_l + gap_r) / 2.0, "y": ra[1] + ra[3] / 2.0, "button": button}));
        self.frames(3);
    }

    /// Right click in the empty time after `clip`, the last on its track.
    fn right_click_after(&mut self, clip: ClipId) {
        let r = self.rect(&format!("timeline.clip.{}", clip.0)).expect("the clip is shown");
        self.ok("ui.click", json!({"x": r[0] + r[2] + 40.0, "y": r[1] + r[3] / 2.0, "button": "right"}));
        self.frames(3);
    }

    /// Start and end of clip `n` on V1.
    fn v1_item(&mut self, n: usize) -> (i64, i64) {
        let item = &self.harness.state().session.active_sequence().unwrap().video_tracks[0].items[n];
        (item.start.0, item.range().end().0)
    }

    fn start(&mut self, c: ClipId) -> i64 {
        self.harness.state_mut().session.active_sequence().unwrap().find_item(c).map(|(_, i)| i.start.0).unwrap()
    }

    fn frame(&mut self, n: i64) -> i64 {
        self.harness.state_mut().session.sequence_rate().tick_of(n).0
    }

    fn gap(&mut self) -> Value {
        self.ok("engine.execute", json!({"command": "sequence.inspect", "params": {}}))["gapSelection"].clone()
    }
}

#[test]
fn clicking_a_gap_selects_it_and_delete_closes_it() {
    let (mut d, a, b) = Driver::two_clips();
    let (f48, f96) = (d.frame(48), d.frame(96));
    d.click_between(a, b, "left");
    let g = d.gap();
    assert_eq!((g["start"].as_i64(), g["end"].as_i64()), (Some(f48), Some(f96)), "the gap is selected: {g}");
    assert!(d.rect("timeline.gap").is_some(), "and drawn");
    d.ok("ui.key", json!({"key": "Delete"}));
    d.frames(3);
    assert_eq!(d.start(b), f48, "Delete closes the gap");
    assert_eq!(d.start(a), 0, "the clip before stays");
    assert_eq!(d.gap(), Value::Null);
    assert!(d.rect("timeline.gap").is_none(), "nothing is drawn any more");
}

#[test]
fn right_clicking_a_gap_offers_ripple_delete() {
    let (mut d, a, b) = Driver::two_clips();
    let f48 = d.frame(48);
    d.click_between(a, b, "right");
    assert!(d.gap().is_object(), "right-clicking selects the gap");
    assert!(d.rect("timeline.gapMenu.edit.rippleDelete").is_some(), "its menu offers Ripple Delete");
    assert!(d.rect("timeline.clipMenu.edit.cut").is_none(), "not the clip menu");
    d.ok("ui.click", json!({"id": "timeline.gapMenu.edit.rippleDelete"}));
    d.frames(3);
    assert_eq!(d.start(b), f48, "Ripple Delete closes the gap");
}

/// #6881: the menu of empty time adds a graphic where the click was, no longer than the free time there.
#[test]
fn right_clicking_empty_time_adds_a_title_there() {
    let (mut d, a, b) = Driver::two_clips();
    let (f48, f96) = (d.frame(48), d.frame(96));
    d.click_between(a, b, "right");
    assert!(d.rect("timeline.gapMenu.edit.rippleDelete").is_some(), "a gap keeps Ripple Delete");
    d.click("timeline.gapMenu.newLayer");
    d.click("timeline.gapMenu.graphics.newText");
    let title = d.v1_item(1);
    assert!(title.0 > f48 && title.0 < f96, "it starts at the click: {title:?}");
    assert_eq!(title.1, f96, "and ends at the next clip");

    d.right_click_after(b);
    assert!(d.rect("timeline.gapMenu.edit.rippleDelete").is_none(), "after the last clip there is no gap to close");
    d.click("timeline.gapMenu.newLayer");
    d.click("timeline.gapMenu.graphics.newRectangle");
    let shape = d.v1_item(3);
    assert!(shape.0 > d.start(b) + f48);
    assert_eq!(shape.1 - shape.0, d.frame(120), "five seconds, to the nearest frame");
    assert_eq!(d.harness.state_mut().session.undo().as_deref(), Some("New Graphic"));
}

/// Ripple Delete would close the gap selected before, not anything where the click was.
#[test]
fn right_clicking_after_the_last_clip_does_not_offer_to_close_an_earlier_gap() {
    let (mut d, a, b) = Driver::two_clips();
    d.click_between(a, b, "left");
    assert!(d.gap().is_object());
    d.right_click_after(b);
    assert!(d.rect("timeline.gapMenu.newLayer").is_some());
    assert!(d.rect("timeline.gapMenu.edit.rippleDelete").is_none());
}

/// Nothing can be added to a locked track, so its empty time after the last clip opens no menu.
#[test]
fn empty_time_of_a_locked_track_opens_no_menu() {
    let (mut d, _, b) = Driver::two_clips();
    let track = d.harness.state().session.active_sequence().unwrap().video_tracks[0].id;
    d.ok("engine.execute", json!({"command": "timeline.setTrack", "params": {"track": track.0, "locked": true}}));
    d.right_click_after(b);
    assert!(d.rect("timeline.gapMenu.newLayer").is_none());
}

#[test]
fn clicking_a_clip_or_after_the_last_clip_drops_the_gap() {
    let (mut d, a, b) = Driver::two_clips();
    let f96 = d.frame(96);
    d.click_between(a, b, "left");
    d.ok("ui.click", json!({"id": format!("timeline.clip.{}", a.0)}));
    d.frames(3);
    assert_eq!(d.gap(), Value::Null, "a clip selection replaces the gap");
    d.click_between(a, b, "left");
    // empty time after the last clip is not a gap
    let rb = d.rect(&format!("timeline.clip.{}", b.0)).unwrap();
    d.ok("ui.click", json!({"x": rb[0] + rb[2] + 30.0, "y": rb[1] + rb[3] / 2.0}));
    d.frames(3);
    assert_eq!(d.gap(), Value::Null);
    d.ok("ui.key", json!({"key": "Delete"}));
    d.frames(3);
    assert_eq!(d.start(b), f96, "Delete with nothing selected moves nothing");
}

#[test]
fn close_gap_can_be_found_assigned_and_run_from_the_shortcut_editor() {
    let (mut d, a, b) = Driver::two_clips();
    let before = serde_json::to_value(&d.harness.state().session.project).unwrap();
    d.ok("ui.menu.invoke", json!({"id":"app.keyboardShortcuts"}));
    d.frames(4);
    d.ok("ui.click", json!({"id":"shortcuts.search"}));
    d.ok("ui.type", json!({"text":"Close Gap"}));
    d.frames(2);
    assert_eq!(d.node_value("shortcuts.search").as_deref(), Some("Close Gap"));
    assert!(d.rect("shortcuts.row.sequence.closeGap").is_some(), "Close Gap must be searchable and assignable");
    d.shot("close-gap-shortcut-found");
    d.ok("ui.click", json!({"id":"shortcuts.cell.sequence.closeGap"}));
    d.frames(3);
    d.shot("close-gap-shortcut-recording");
    // the recording cell holds key focus: Close Gap's shortcut cell, not its hold cell
    assert_eq!(d.focused_key().as_deref(), Some("shortcuts.cell.sequence.closeGap"));
    d.ok("ui.key", json!({"key":"Alt+Shift+F8"}));
    d.frames(3);
    assert_eq!(d.harness.state().session.shortcuts.primary("sequence.closeGap").as_deref(), Some("Alt+Shift+F8"));
    d.shot("close-gap-shortcut-assigned");
    d.ok("ui.click", json!({"id":"shortcuts.ok"}));
    d.click_between(a, b, "left");
    assert_eq!(serde_json::to_value(&d.harness.state().session.project).unwrap(), before, "shortcut editing and gap selection do not edit the project");
    let undo = d.harness.state().session.history.undo.len();
    d.ok("ui.key", json!({"key":"Alt+Shift+F8"}));
    d.frames(3);
    assert_eq!(d.start(b), d.frame(48));
    assert_eq!(d.start(a), 0);
    assert_eq!(d.gap(), Value::Null);
    assert_eq!(d.harness.state().session.history.undo.len(), undo + 1);
    d.shot("close-gap-shortcut-result");
    d.ok("engine.execute", json!({"command":"edit.undo","params":{}}));
    assert_eq!(serde_json::to_value(&d.harness.state().session.project).unwrap(), before);
}

/// A small gap must not be mistaken for the outer trim handle of an adjacent clip.
#[test]
fn right_clicking_a_narrow_gap_opens_its_menu_and_closes_it() {
    let (mut d, a, b) = Driver::two_clips_at(50);
    let before = d.harness.state().session.project.clone();
    let ra = d.rect(&format!("timeline.clip.{}", a.0)).unwrap();
    let rb = d.rect(&format!("timeline.clip.{}", b.0)).unwrap();
    let width = rb[0] - (ra[0] + ra[2]);
    let edge = d.harness.state().tl.zones.as_ref().expect("the timeline was shown").edge;
    assert!(width > 0.0 && width < 2.0 * f64::from(edge), "narrow gap: {width}px");

    d.click_between(a, b, "right");
    assert!(d.gap().is_object(), "right-clicking the gap selects it");
    assert!(d.rect("timeline.gapMenu.edit.rippleDelete").is_some());
    assert!(d.rect("timeline.editPointMenu.rippleIn").is_none(), "not the adjacent clip edge");
    d.ok("ui.click", json!({"id": "timeline.gapMenu.edit.rippleDelete"}));
    d.frames(3);
    let f48 = d.frame(48);
    assert_eq!(d.start(b), f48);
    let q = d.harness.state().session.active_sequence().unwrap();
    assert_eq!(q.audio_tracks[0].items[1].start.0, f48, "linked sound moves with picture");
    assert_eq!(d.gap(), Value::Null);
    assert_eq!(d.harness.state_mut().session.undo().as_deref(), Some("Ripple Delete"));
    assert_eq!(*d.harness.state().session.project, *before);
}
