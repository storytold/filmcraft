//! Saved text styles in the Properties panel: the style picker of a title applies a style.

use crate::support::{Drive, Launch, builder, demo_session, driver};
use serde_json::json;

driver!(Driver);

/// Picking a style in a title's style picker applies it (one `textStyle.apply`).
#[test]
fn style_picker_applies_style() {
    let mut d = Driver::open(demo_session(), builder());
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.exec("playhead.set", json!({"seconds": 2}));
    let clip = d.exec("graphics.newText", json!({"text": "Title"}))["clip"].as_u64().expect("clip");
    d.exec("graphics.selectLayer", json!({"clip": clip, "layers": [0]}));
    let style = d.exec("textStyle.create", json!({"name": "YouTube Yellow", "from": {"clip": clip}}))["id"].as_u64().expect("style id");
    d.exec("textStyle.unlink", json!({"clip": clip}));
    d.frames(4);
    d.wait_for("graphics.style.picker");
    d.click("graphics.style.picker");
    d.frames(2);
    let option = format!("graphics.style.picker.option.{style}");
    d.wait_for(&option);
    d.click(&option);
    d.frames(2);
    let last = d.app().session.journal.last().cloned().expect("a journal entry");
    assert_eq!(last.0, "textStyle.apply", "{last:?}");
    assert_eq!(last.1["id"], json!(style), "{last:?}");
}

/// The style name window belongs to the title it was opened for: selecting another title closes
/// it, so no style is made from a title that is no longer shown.
#[test]
fn create_window_closes_when_the_title_changes() {
    let mut d = Driver::open(demo_session(), builder());
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.exec("playhead.set", json!({"seconds": 2}));
    let first = d.exec("graphics.newText", json!({"text": "First"}))["clip"].as_u64().expect("clip");
    d.exec("graphics.selectLayer", json!({"clip": first, "layers": [0]}));
    d.frames(4);
    d.wait_for("graphics.style.picker");
    d.click("graphics.style.picker");
    d.frames(2);
    d.wait_for("graphics.style.save");
    d.click("graphics.style.save");
    d.frames(3);
    d.wait_for("graphics.style.create.name");
    d.exec("playhead.set", json!({"seconds": 6}));
    let second = d.exec("graphics.newText", json!({"text": "Second"}))["clip"].as_u64().expect("clip");
    d.exec("graphics.selectLayer", json!({"clip": second, "layers": [0]}));
    d.frames(6);
    assert!(d.has("graphics.style.picker"), "the second title shows its picker");
    assert!(!d.has("graphics.style.create.name"), "the name window opened for the first title closed");
}
