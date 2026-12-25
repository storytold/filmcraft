//! The Razor tool (C) on a caption in the Timeline cuts it, as it cuts clips. The real
//! `FilmcraftApp` under `egui_kittest` with the demo project.

use super::caption_option_drag_ui::Driver;
use crate::support::{Drive, Launch};
use egui::{Modifiers, Pos2};
use serde_json::json;

impl Driver {
    fn click_at(&mut self, at: Pos2) {
        self.drag_with(at, at, 0, Modifiers::NONE);
    }
}

/// With the Razor tool (C), a click on a caption in the Timeline cuts it in two there. The
/// caption blocks took the click for selecting and moving whatever the tool, so it did nothing.
#[test]
fn razor_tool_splits_a_caption() {
    let mut d = Driver::demo_snap_off();
    let id = d.exec("captions.add", json!({"seconds": 2.0, "durationSeconds": 4.0, "text": "cut me"}))["caption"].as_u64().expect("id");
    d.ok("ui.set", json!({"tool": "razor"}));
    let r = d.rect(&format!("timeline.caption.{id}")).expect("caption block");
    d.click_at(r.center());
    let caps = d.captions();
    assert_eq!(caps.len(), 2, "the caption was cut: {caps:?}");
    assert_eq!(caps[0].1, caps[1].0, "the halves meet at the cut");
    assert!(caps.iter().all(|c| c.2 == "cut me"));
}

/// A split is announced once as a polite live status, including when the playhead cuts nothing.
fn split_status(d: &Driver, text: &str) -> bool {
    use egui::accesskit::{Live, Role};
    use egui_kittest::kittest::{NodeT, Queryable};
    d.harness.query_all_by_label_contains(text).any(|node| node.accesskit_node().role() == Role::Status && node.accesskit_node().live() == Live::Polite)
}

#[test]
fn clip_split_commands_and_razor_announce_their_results() {
    let mut d = Driver::demo_snap_off();
    let (clip, midpoint) = {
        let seq = d.app().session.active_sequence().expect("sequence");
        let clip = &seq.video_tracks[0].items[0];
        (clip.id.0, clip.start + filmcraft_time::Tick(clip.duration.0 / 2))
    };
    d.exec("timeline.select", json!({"clips": [clip]}));
    let invoke = |d: &mut Driver, id: &str, time: filmcraft_time::Tick| d.ok("ui.menu.invoke", json!({"id": id, "params": {"time": time.0}}));
    let result = invoke(&mut d, "sequence.addEdit", midpoint);
    assert!(result["cuts"].as_u64().is_some_and(|n| n > 0));
    assert!(split_status(&d, "Split made"));
    d.frames(20);
    assert!(!split_status(&d, "Split made"), "the transient status expires");

    d.exec("edit.undo", json!({}));
    let result = invoke(&mut d, "sequence.addEditAllTracks", midpoint);
    assert!(result["cuts"].as_u64().is_some_and(|n| n > 0));
    assert!(split_status(&d, "Split made"));
    d.frames(20);
    let result = invoke(&mut d, "sequence.addEditAllTracks", filmcraft_time::Tick::ZERO);
    assert_eq!(result["cuts"], 0);
    assert!(split_status(&d, "Nothing split"));
    d.frames(20);

    assert!(!split_status(&d, "Split made"), "no earlier split status remains");
    d.ok("ui.set", json!({"tool": "razor"}));
    let rect = d.rect(&format!("timeline.clip.{clip}")).expect("first clip on screen");
    let before = d.app().session.active_sequence().expect("sequence").video_tracks[0].items.len();
    let at = rect.center();
    let push = |d: &mut Driver, event: egui::Event| d.harness.input_mut().events.push(event);
    push(&mut d, egui::Event::PointerMoved(at));
    d.frames(1);
    push(&mut d, egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    d.frames(1);
    push(&mut d, egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    let mut heard = false;
    for _ in 0..4 {
        d.frames(1);
        heard |= split_status(&d, "Split made");
    }
    assert!(heard, "the Razor click announces its actual split");
    let after = d.app().session.active_sequence().expect("sequence").video_tracks[0].items.len();
    assert!(after > before, "the Razor click actually split the video clip");
}
