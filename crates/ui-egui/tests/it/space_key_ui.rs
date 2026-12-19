//! The Space bar is Play/Stop wherever the pointer last clicked: a click that puts the keys on a clip, a toolbar
//! button, a tool or a number field does not take Space from the transport. Text being typed keeps its Space, and so
//! does a control the keyboard moved the focus to.

use crate::support::{Drive, Launch, driver, egui_rect, reveal_in_effect_controls};
use filmcraft_project::BinEntry;
use serde_json::json;

driver!(Driver);

/// The demo with its first audio clip selected and shown in Effect Controls; the clip's id.
fn with_a_clip_shown() -> (Driver, u64) {
    let mut d = Driver::demo();
    let seq = d.exec("sequence.inspect", json!({}));
    let clip = seq["audio"][0]["items"][0]["clip"].as_u64().expect("the demo has an audio clip");
    d.exec("timeline.select", json!({"clips": [clip]}));
    d.ok("ui.panel.show", json!({"panel": "EffectControls"}));
    d.frames(4);
    (d, clip)
}

/// A pointer click on the element `id`, as the mouse makes it (`ui.click {id}` asks for the focus instead): on its
/// middle, or on the title line of a section, whose element is as tall as its rows.
fn click_on(d: &mut Driver, id: &str) {
    let rect = egui_rect(d.expect_rect(id));
    let at = if id.contains(".section.") { egui::pos2(rect.left() + 40.0, rect.top() + 10.0) } else { rect.center() };
    d.ok("ui.click", json!({"x": at.x, "y": at.y}));
    d.frames(2);
}

/// Presses Space and gives whether the sequence plays after it.
fn space(d: &mut Driver) -> bool {
    d.ok("ui.key", json!({"key": "Space"}));
    d.frames(2);
    d.app().playback.playing
}

/// A click that puts the keys on a control (a clip, a toolbar button, a tool, a section header, the picture) leaves
/// Space with the transport: it plays and stops, and presses nothing a second time.
#[test]
fn space_plays_after_a_click_on_a_control() {
    let (_, clip) = with_a_clip_shown();
    let clip = format!("timeline.clip.{clip}");
    for id in [clip.as_str(), "timeline.toggle.snap", "timeline.toggle.linked", "tools.Razor", "effectControls.effect.volume", "program.picture"] {
        let (mut d, _) = with_a_clip_shown();
        if id.starts_with("effectControls.") {
            reveal_in_effect_controls(&mut d, id, |d, id| d.expect_rect(id));
        }
        click_on(&mut d, id);
        let snapping = d.app().session.state.snapping;
        assert!(!d.app().playback.playing, "{id}: nothing plays before the key");
        assert!(space(&mut d), "{id}: Space plays after a click on it");
        assert!(!space(&mut d), "{id}: and stops again");
        assert_eq!(d.app().session.state.snapping, snapping, "{id}: Space pressed no button");
    }
}

/// A click on a track beside its clips (its header, the empty part of its lane) puts the keys on the track's row:
/// Space still plays and stops.
#[test]
fn space_plays_after_a_click_on_a_track_beside_its_clips() {
    for (what, along) in [("the header", 0.18), ("the empty lane", 0.95)] {
        let (mut d, _) = with_a_clip_shown();
        // the demo's top video track holds no clip
        let row = egui_rect(d.expect_rect("timeline.track.V3"));
        let at = egui::pos2(row.left() + row.width() * along, row.center().y);
        d.ok("ui.click", json!({"x": at.x, "y": at.y}));
        d.frames(2);
        let focus = d.ok("ui.inspect", json!({}))["keyboardFocus"]["elementIds"].to_string();
        assert!(focus.contains("timeline.track.V3"), "premise: the click on {what} put the keys on the track's row, not on {focus}");
        assert!(!d.app().playback.playing, "{what}: nothing plays before the key");
        assert!(space(&mut d), "{what}: Space plays after a click on it");
        assert!(!space(&mut d), "{what}: and stops again");
    }
}

/// With the keys on the Program picture, Space plays whichever tool is picked after: a timeline tool (Razor, Ripple)
/// hosts nothing on the picture, and the picture still leaves Space to the transport.
#[test]
fn space_plays_after_a_click_on_the_picture_with_any_tool() {
    for tool in ["tools.Selection", "tools.TrackSelectForward", "tools.Ripple", "tools.Razor", "tools.Slip", "tools.Pen", "tools.Hand", "tools.Type"] {
        let (mut d, _) = with_a_clip_shown();
        click_on(&mut d, "program.picture");
        click_on(&mut d, tool);
        assert!(!d.app().playback.playing, "{tool}: nothing plays before the key");
        assert!(space(&mut d), "{tool}: Space plays after a click on the picture");
        assert!(!space(&mut d), "{tool}: and stops again");
    }
}

/// A value typed into a number field and entered leaves Space with the transport; while the text is typed, Space is
/// the text's.
#[test]
fn space_plays_after_a_typed_value_and_not_while_typing() {
    const LEVEL: &str = "properties.volume.level.value";
    let (mut d, _) = with_a_clip_shown();
    d.ok("ui.click", json!({"id": LEVEL}));
    d.frames(2);
    assert!(d.harness.ctx.text_edit_focused(), "the click starts an edit");
    assert!(!space(&mut d), "Space is the text's while it is typed");
    d.ok("ui.key", json!({"key": "Escape"}));
    d.frames(2);

    let (mut d, _) = with_a_clip_shown();
    d.ok("ui.click", json!({"id": LEVEL}));
    d.frames(2);
    d.ok("ui.key", json!({"key": "Cmd+A"}));
    d.ok("ui.type", json!({"text": "-3"}));
    d.ok("ui.key", json!({"key": "Enter"}));
    d.frames(2);
    assert!(!d.harness.ctx.text_edit_focused(), "Enter ends the edit");
    assert!(space(&mut d), "Space plays after the value is entered");
}

/// Focus moved by the keyboard keeps Space for the control it is on: Tab to a toolbar button, Space presses it.
#[test]
fn space_presses_a_control_the_keyboard_went_to() {
    let (mut d, _) = with_a_clip_shown();
    click_on(&mut d, "timeline.toggle.snap");
    d.ok("ui.key", json!({"key": "Tab"}));
    d.frames(2);
    assert!(!space(&mut d), "Space is the focused control's, not Play");
}

/// Space plays the Source clip after a click on its picture.
#[test]
fn space_plays_the_source_clip_after_a_click_on_its_picture() {
    let mut d = Driver::demo();
    let item = {
        let p = &d.harness.state().session.project;
        let bins = p.root.children.iter().filter_map(|e| if let BinEntry::Bin(b) = e { Some(b) } else { None });
        bins.flat_map(|b| &b.children).find_map(|e| match e {
            BinEntry::Item(i) if p.item(*i).is_some_and(|it| it.duration().0 > 0) => Some(*i),
            _ => None,
        })
    };
    let item = item.expect("the demo has footage");
    d.exec("source.open", json!({"item": item.0}));
    d.frames(3);
    click_on(&mut d, "source.picture");
    assert!(!d.app().source_playback.clock.playing);
    d.ok("ui.key", json!({"key": "Space"}));
    d.frames(2);
    assert!(d.app().source_playback.clock.playing, "Space plays the Source clip");
    assert!(!d.app().playback.playing, "and not the sequence");
}
