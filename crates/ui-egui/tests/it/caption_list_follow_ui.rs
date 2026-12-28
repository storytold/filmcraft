//! The Text panel's Captions list follows the playhead and edits caption timing.
//! The real `FilmcraftApp` under `egui_kittest` with the demo project.

use super::caption_option_drag_ui::Driver;
use crate::support::{Drive, Launch};
use serde_json::json;

/// The Captions list keeps the caption under the playhead in view as the playhead moves on.
#[test]
fn captions_list_follows_the_playhead() {
    let mut d = Driver::demo_snap_off();
    let mut last = 0;
    for i in 0..30 {
        last = d.exec("captions.add", json!({"seconds": i as f64, "durationSeconds": 0.5, "text": format!("word {i}")}))["caption"].as_u64().expect("id");
    }
    d.ok("ui.panel.show", json!({"panel": "Text"}));
    d.ok("ui.click", json!({"id": "text.tab.Captions"}));
    d.exec("playhead.set", json!({"seconds": 0.0}));
    let top = d.rect("text.captions.search").expect("search").max.y;
    let bottom = d.rect("text.captions.style.font").expect("style strip").min.y;
    let row = format!("text.captions.{last}.row");
    let before = d.rect(&row).expect("last row");
    assert!(before.center().y > bottom, "the last caption starts out of view: {before:?} below {bottom}");
    d.exec("playhead.set", json!({"seconds": 29.2}));
    d.frames(30);
    let after = d.rect(&row).expect("last row");
    assert!(after.center().y > top && after.center().y < bottom, "the playhead's caption is in view: {after:?} in {top}..{bottom}");
}

#[test]
fn caption_rows_edit_both_edges_in_the_sequence_display_format() {
    for (display, start_label, end_label, original_end_label) in [
        ("timecode", "00:00:02:04", "00:00:03:05", "00:00:04:00"),
        ("frames", "52", "77", "96"),
        ("feet35", "3+04", "4+13", "6+00"),
        ("feet16", "1+12", "1+37", "2+16"),
    ] {
        let mut d = Driver::demo_snap_off();
        d.exec("sequence.settings", json!({"fps": 24, "dropFrame": false, "videoDisplay": display}));
        let rate = d.harness.state().session.sequence_rate();
        let tick = |frame| rate.tick_of(frame).0;
        let id = d.exec("captions.add", json!({"time": tick(24), "durationSeconds": 3, "text": "Title"}))["caption"].as_u64().unwrap();
        d.ok("ui.panel.show", json!({"panel": "Text"}));
        d.click("text.tab.Captions");
        let start = format!("text.captions.{id}.in");
        let end = format!("text.captions.{id}.out");
        let span = |d: &mut Driver| {
            let captions = d.captions();
            (captions[0].0, captions[0].1)
        };
        let history = |d: &mut Driver| d.exec("history.list", json!({}))["undo"].as_array().unwrap().len();
        let type_edge = |d: &mut Driver, field: &str, text: &str, key: &str| {
            d.click(field);
            d.ok("ui.key", json!({"key": "A", "command": true}));
            d.ok("ui.type", json!({"text": text}));
            d.ok("ui.key", json!({"key": key}));
            d.frames(3);
        };
        let before = history(&mut d);
        assert_eq!(span(&mut d), (tick(24), tick(96)), "{display}: original span");
        type_edge(&mut d, &start, start_label, "Enter");
        assert_eq!(span(&mut d), (tick(52), tick(96)), "{display}: editing Start leaves End alone");
        type_edge(&mut d, &end, end_label, "Enter");
        assert_eq!(span(&mut d), (tick(52), tick(77)), "{display}: editing End leaves Start alone");
        assert_eq!(history(&mut d), before + 2);

        type_edge(&mut d, &end, original_end_label, "Escape");
        assert_eq!(span(&mut d), (tick(52), tick(77)), "{display}: Escape discards a valid draft");
        assert_eq!(history(&mut d), before + 2);
        if display == "feet16" {
            type_edge(&mut d, &end, start_label, "Enter");
            assert_eq!(span(&mut d), (tick(52), tick(77)), "the range cannot have zero length");
            assert_eq!(history(&mut d), before + 2);
        }

        d.click("text.tab.Graphics");
        d.click("text.tab.Captions");
        for (field, label) in [(&start, start_label), (&end, end_label)] {
            let elements = d.ok("ui.elements", json!({"prefix": field}));
            let edge = elements.as_array().unwrap().iter().find(|element| element["id"].as_str() == Some(field.as_str())).expect("caption edge field");
            assert_eq!(edge["value"].as_str(), Some(label), "{display}: reopened {field}");
        }
        d.exec("edit.undo", json!({}));
        assert_eq!(span(&mut d), (tick(52), tick(96)), "{display}: Undo reverts only End");
        d.exec("edit.undo", json!({}));
        assert_eq!(span(&mut d), (tick(24), tick(96)), "{display}: Undo restores Start");
    }
}

#[test]
fn shift_click_selects_the_caption_range_from_the_same_anchor() {
    let mut d = Driver::demo_snap_off();
    let ids: Vec<_> = (0..4)
        .map(|i| d.exec("captions.add", json!({"seconds": i, "durationSeconds": 0.5, "text": format!("Caption {i}")}))["caption"].as_u64().unwrap())
        .collect();
    d.ok("ui.panel.show", json!({"panel": "Text"}));
    d.click("text.tab.Captions");

    d.click(&format!("text.captions.{}.goto", ids[0]));
    for (index, part) in [(3, "goto"), (2, "text")] {
        d.ok("ui.click", json!({"id": format!("text.captions.{}.{part}", ids[index]), "shift": true}));
        d.frames(3);
        let mut selected: Vec<_> = d.harness.state().session.state.caption_selection.iter().map(|id| id.0).collect();
        selected.sort_unstable();
        assert_eq!(selected, ids[..=index]);
    }
}

#[test]
fn focus_with_shift_held_selects_the_caption_whose_text_gains_focus() {
    let mut d = Driver::demo_snap_off();
    let ids: Vec<_> = (0..2)
        .map(|i| d.exec("captions.add", json!({"seconds": i, "durationSeconds": 0.5, "text": format!("Caption {i}")}))["caption"].as_u64().unwrap())
        .collect();
    d.ok("ui.panel.show", json!({"panel": "Text"}));
    d.click("text.tab.Captions");

    let focused = |d: &Driver| d.harness.ctx.memory(|m| m.focused());
    d.click(&format!("text.captions.{}.text", ids[0]));
    let first = focused(&d).expect("first caption text has focus");
    d.click(&format!("text.captions.{}.text", ids[1]));
    assert_ne!(focused(&d), Some(first));
    assert_eq!(d.harness.state().session.state.caption_selection, vec![filmcraft_project::ClipId(ids[1])]);

    // Give the inline field the same focus change a backward keyboard traversal delivers.
    d.harness.input_mut().events.push(egui::Event::ModifiersChanged(egui::Modifiers::SHIFT));
    d.harness.input_mut().events.push(egui::Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
        action: egui::accesskit::Action::Focus,
        target_tree: egui::accesskit::TreeId::ROOT,
        target_node: first.accesskit_id(),
        data: None,
    }));
    d.frames(1);
    assert_eq!(focused(&d), Some(first));
    assert_eq!(d.harness.state().session.state.caption_selection, vec![filmcraft_project::ClipId(ids[0])]);
}
