//! The Text panel's empty states are a feature's invitation, larger than the other panels' (row 1778): production drew
//! Add captions with 200 px buttons, stacked, where its other empty states kept their buttons to their labels.

use super::caption_option_drag_ui::Driver;
use crate::support::{Drive, Launch};
use serde_json::json;

/// Add captions stacks its two buttons at one width, near production's 200 px, wider than either label needs, inside
/// the panel.
#[test]
fn the_add_captions_empty_state_draws_its_buttons_at_the_feature_width() {
    let mut d = Driver::demo_snap_off();
    d.ok("ui.panel.show", json!({"panel": "Text"}));
    d.ok("ui.click", json!({"id": "text.tab.Captions"}));
    d.frames(5);
    let panel = d.rect("text.captions").expect("the Add captions empty state");
    let new_track = d.rect("text.captions.newTrack").expect("New caption track");
    let import = d.rect("text.captions.import").expect("Import");
    assert!((new_track.width() - import.width()).abs() < 1.0, "the stacked buttons share a width: {new_track:?} and {import:?}");
    assert!(new_track.width() > 180.0, "the buttons are a feature's, about production's 200 px: {new_track:?}");
    assert!(panel.contains_rect(new_track) && panel.contains_rect(import), "the buttons stay in the panel: {panel:?}");
}
