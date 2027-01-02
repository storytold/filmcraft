//! Escape during a drag abandons it (#580): moving a clip on the Timeline, a value drag in
//! Properties, and the Media Browser and Program panel gestures. Each test also makes the same drag
//! without Escape, so it shows the drag would otherwise have done something.

use crate::support::{Drive, Launch, driver, f32x4, rect_of, reveal_in_graphics_panel};
use serde_json::json;

driver! {
    Driver;
    fn after_ok(&mut self) {
        self.frames(2);
    }
}

impl Driver {
    fn rect(&mut self, id: &str) -> [f32; 4] {
        f32x4(self.expect_rect(id))
    }
    fn send(&mut self, e: egui::Event) {
        self.harness.input_mut().events.push(e);
        self.frames(1);
    }
    /// A left-button drag in 12 steps, with Escape pressed half way (and released a step later) when `escape`.
    fn drag(&mut self, from: egui::Pos2, to: egui::Pos2, escape: bool) {
        self.drag_with_cancel_check(from, to, escape, |_| {});
    }

    fn drag_with_cancel_check(&mut self, from: egui::Pos2, to: egui::Pos2, escape: bool, before_escape: impl Fn(&Self)) {
        let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
        self.send(egui::Event::PointerMoved(from));
        self.send(button(from, true));
        for k in 1..=12 {
            self.send(egui::Event::PointerMoved(from.lerp(to, k as f32 / 12.0)));
            if escape && k == 6 {
                before_escape(self);
                self.send(egui::Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() });
            }
            // A user releases Escape before pressing it again: without the release, the next drag's
            // Escape is a held key's repeat, as egui and the runtime count it.
            if escape && k == 7 {
                self.send(egui::Event::Key { key: egui::Key::Escape, physical_key: None, pressed: false, repeat: false, modifiers: Default::default() });
            }
        }
        self.send(button(to, false));
        self.frames(4);
    }
    fn project(&self) -> String {
        self.harness.state().session.project.to_json().to_string()
    }
    fn undo_len(&self) -> usize {
        self.harness.state().session.history.undo.len()
    }
}

fn centre(r: [f32; 4]) -> egui::Pos2 {
    egui::pos2(r[0] + r[2] / 2.0, r[1] + r[3] / 2.0)
}

#[test]
fn escape_puts_a_moved_timeline_clip_back() {
    let mut d = Driver::demo();
    let clip = d.harness.state().session.active_sequence().unwrap().video_tracks[0].items[0].id;
    d.ok("engine.execute", json!({"command": "timeline.select", "params": {"clips": [clip.0]}}));
    let (before, undo) = (d.project(), d.undo_len());
    let from = centre(d.rect(&format!("timeline.clip.{}", clip.0)));
    let to = from + egui::vec2(120.0, 0.0);
    d.drag(from, to, true);
    assert_eq!(d.project(), before, "the clip stayed where it was");
    assert_eq!(d.undo_len(), undo, "nothing to undo");
    assert!(d.harness.state().session.state.selection.contains(&clip), "the clip is still selected (with its linked audio)");
    d.drag(from, to, false);
    assert_ne!(d.project(), before, "without Escape the same drag moves the clip");
}

/// Escape during a drag of a Properties value restores the value, leaves nothing on the undo
/// stack, and the next drag without Escape commits one step. A colour picker's drag takes the same
/// path (`value_edit::run`).
#[test]
fn escape_takes_back_a_value_drag_in_properties() {
    use craft::ui::runtime::pointer::press_winner_at;
    use filmcraft_project::graphic_design::RollMode;

    let mut d = Driver::demo();
    let clip = d.ok("engine.execute", json!({"command": "graphics.newText", "params": {"text": "Hi"}}))["clip"].as_u64().expect("graphic clip");
    d.ok("engine.execute", json!({"command": "timeline.select", "params": {"clips": [clip]}}));
    d.ok("ui.panel.show", json!({"panel": "Properties"}));
    d.frames(4);
    let scale = |d: &Driver| {
        let session = &d.harness.state().session;
        let (_, item) = session.active_sequence().unwrap().find_item(filmcraft_project::ClipId(clip)).unwrap();
        item.effect("graphic_text").unwrap().param("scale").unwrap().value_at(filmcraft_time::Tick::ZERO).as_f64().unwrap()
    };
    for mode in [RollMode::Off, RollMode::Roll] {
        if mode == RollMode::Roll {
            d.ok("engine.execute", json!({"command": "graphics.setRoll", "params": {"clip": clip, "mode": "roll"}}));
        }
        let item = d.harness.state().session.active_sequence().unwrap().find_item(filmcraft_project::ClipId(clip)).unwrap().1;
        assert_eq!(item.graphic.as_deref().map_or(RollMode::Off, |meta| meta.roll.mode), mode);

        let (before, scale_before, undo) = (d.project(), scale(&d), d.undo_len());
        let drag_scale = |d: &mut Driver, escape| {
            const FIELD: &str = "graphics.prop.scale";
            let before_reveal = d.project();
            reveal_in_graphics_panel(d, "panel.Properties", FIELD);
            let field = d.find_element(FIELD).expect("the Scale field");
            let widget_id = field["widgetId"].as_str().unwrap().parse::<u64>().unwrap();
            let from = centre(f32x4(rect_of(&field)));
            assert_eq!(d.project(), before_reveal, "scrolling Properties did not edit a numeric field");
            d.send(egui::Event::PointerMoved(from));
            let winner = press_winner_at(&d.harness.ctx, from);
            assert_eq!(winner.map(|(owner, _)| owner.value()), Some(widget_id), "{mode:?}: the physical press reaches Scale at {from:?}: {winner:?}");
            d.drag_with_cancel_check(from, from + egui::vec2(40.0, 0.0), escape, |d| {
                assert!(scale(d) > scale_before, "{mode:?}: the rightward drag changes Scale before Escape");
            });
        };
        drag_scale(&mut d, true);
        assert_eq!(scale(&d), scale_before, "the scale is back to what it was");
        assert_eq!(d.project(), before, "Escape leaves the project unchanged");
        assert_eq!(d.undo_len(), undo, "nothing to undo");
        assert!(d.harness.state().session.history.redo.is_empty(), "nothing to redo");
        drag_scale(&mut d, false);
        assert!(scale(&d) > scale_before, "{mode:?}: without Escape the same rightward drag increases Scale");
        assert_eq!(d.undo_len(), undo + 1, "as one undo step");
        d.ok("engine.execute", json!({"command": "edit.undo", "params": {}}));
        assert_eq!(d.project(), before, "one undo restores the project");
    }
}

#[test]
fn properties_reports_an_animated_companion_outside_the_playhead() {
    let mut d = Driver::demo();
    let items = &d.harness.state().session.active_sequence().unwrap().video_tracks[0].items;
    let (clip, other, start) = (items[0].id.0, items[1].id.0, items[1].start.0);
    d.ok("engine.execute", json!({"command": "playhead.set", "params": {"time": 0}}));
    d.ok(
        "engine.execute",
        json!({"command": "effects.setParam", "params": {
            "clip": other, "effect": "motion", "param": "scale", "value": 90.0, "keyframe": true, "time": start
        }}),
    );
    d.ok("engine.execute", json!({"command": "timeline.select", "params": {"clips": [clip, other]}}));
    d.ok("ui.panel.show", json!({"panel": "Properties"}));
    d.frames(4);
    d.app().ui.status.clear();
    let from = centre(d.rect("properties.motion.scale.value"));
    d.drag(from, from + egui::vec2(15.0, 0.0), false);
    let status = &d.app().ui.status;
    assert!(status.contains(&other.to_string()) && status.contains("playhead"), "{status}");
}

/// A first drag of Crop ▸ Left on a clip without Crop applies the effect with the value: Escape takes both back,
/// and the drag without Escape keeps both as one undo step.
#[test]
fn escape_takes_back_the_crop_a_first_crop_drag_applied() {
    let mut d = Driver::demo();
    let clip = d.harness.state().session.active_sequence().unwrap().video_tracks[0].items[0].id;
    d.ok("engine.execute", json!({"command": "timeline.select", "params": {"clips": [clip.0]}}));
    d.ok("ui.panel.show", json!({"panel": "Properties"}));
    d.frames(4);
    let crop = |d: &Driver| d.harness.state().session.active_sequence().unwrap().find_item(clip).unwrap().1.effect("crop").is_some();
    assert!(!crop(&d), "the demo clip starts without Crop");
    let from = centre(d.rect("properties.crop.left.value"));
    let to = from + egui::vec2(40.0, 0.0);
    let (before, undo) = (d.project(), d.undo_len());
    d.drag(from, to, true);
    assert!(!crop(&d), "the cancelled drag left no Crop");
    assert_eq!(d.project(), before);
    assert_eq!(d.undo_len(), undo, "nothing to undo");
    d.drag(from, to, false);
    assert!(crop(&d), "without Escape the drag applies Crop");
    assert_eq!(d.undo_len(), undo + 1, "Crop and its value are one undo step");
    d.ok("engine.execute", json!({"command": "edit.undo", "params": {}}));
    assert_eq!(d.project(), before, "one undo takes back the Crop and its value");
}

#[test]
fn escape_keeps_the_media_browser_thumbnail_size_on_release() {
    let dir = tempfile::tempdir().unwrap();
    let mut d = Driver::open(crate::support::in_browser_dir(crate::support::demo_session(), dir.path()), crate::support::builder());
    d.ok("ui.panel.show", json!({"panel": "MediaBrowser"}));
    d.ok("ui.set", json!({"focused": "MediaBrowser"}));
    d.ok("ui.menu.invoke", json!({"id": "window.maximizeFrame"}));
    d.ok("engine.execute", json!({"command": "mediaBrowser.navigate", "params": {"path": dir.path()}}));
    d.ok("engine.execute", json!({"command": "mediaBrowser.settings", "params": {"view": "thumbnails", "thumbnailSize": 100.0}}));
    let size = |d: &Driver| d.harness.state().session.prefs.media_browser.thumbnail_size;
    let start = size(&d);
    let r = d.rect("mediaBrowser.thumbnailSize");
    let (from, to) = (egui::pos2(r[0] + r[2] * 0.25, r[1] + r[3] / 2.0), egui::pos2(r[0] + r[2] * 0.8, r[1] + r[3] / 2.0));
    d.drag(from, to, true);
    assert_eq!(size(&d), start, "releasing after Escape does not commit the preview size");
    d.drag(from, to, false);
    assert!(size(&d) > start, "the next ordinary drag changes the preference");
}

#[test]
fn escape_keeps_delayed_guide_releases_from_adding_moving_or_removing() {
    let mut d = Driver::demo();
    d.ok("ui.menu.invoke", json!({"id": "view.showRulers"}));
    let guides = |d: &mut Driver| d.ok("ui.inspect", json!({}))["ui"]["program"]["guides"].clone();
    let empty = guides(&mut d);
    let ruler_x = centre(d.rect("program.ruler.left")).x;
    let pic = d.rect("program.picture");
    let ruler = egui::pos2(ruler_x, pic[1] + pic[3] / 2.0);
    let inside = egui::pos2(pic[0] + pic[2] * 0.4, ruler.y);

    d.drag(ruler, inside, true);
    assert_eq!(guides(&mut d), empty, "a cancelled ruler drag does not add a guide");
    d.drag(ruler, inside, false);
    let original = guides(&mut d);
    assert_eq!(original.as_array().unwrap().len(), 1, "the next ordinary ruler drag adds a guide");

    let from = centre(d.rect("program.guide.0"));
    let moved = from + egui::vec2(pic[2] * 0.2, 0.0);
    d.drag(from, moved, true);
    assert_eq!(guides(&mut d), original, "a cancelled guide drag restores its starting position");
    d.drag(from, egui::pos2(ruler.x, from.y), true);
    assert_eq!(guides(&mut d), original, "a cancelled release onto the ruler does not remove the guide");
    d.drag(from, moved, false);
    assert_ne!(guides(&mut d), original, "the next ordinary guide drag moves it");
}
