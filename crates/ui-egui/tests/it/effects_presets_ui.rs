//! Presets of the Effects panel: Delete Preset in a user preset's context menu asks first, because a deleted preset
//! is gone for good (the preset library lives outside the project, so the project's Undo cannot bring it back).

use crate::support::{Drive, Launch, builder, demo_session, driver, save_shot, with_shots};
use serde_json::json;

driver!(Driver);

/// The user preset the tests save and delete.
const NAME: &str = "Kept Glow";
/// The Delete Preset confirmation's Delete and Cancel buttons.
const DELETE: &str = "effects.deletePreset.ok";
const CANCEL: &str = "effects.deletePreset.cancel";

impl Driver {
    /// Whether the preset library lists `NAME`.
    fn listed(&mut self) -> bool {
        self.app().session.presets.all().iter().any(|p| p.name == NAME)
    }

    /// Searches the Effects panel for `NAME`, right-clicks its row and chooses Delete Preset.
    fn choose_delete(&mut self) {
        self.ok("ui.set", json!({"effectsSearch": NAME}));
        self.frames(3);
        let row = format!("effects.preset.{NAME}");
        assert!(self.has(&row), "{:?}", self.ids("effects.preset."));
        self.ok("ui.click", json!({"id": row, "button": "right"}));
        self.frames(3);
        self.click("effects.presetMenu.delete");
    }
}

/// Delete Preset opens a confirmation and deletes nothing; Cancel, Escape and Enter (Cancel is the default answer)
/// keep the preset; Delete removes it and the status line names it. The project and its undo steps stay as they were
/// through the whole flow.
#[test]
fn delete_preset_asks_first_and_leaves_undo_alone() {
    let mut d = Driver::open(demo_session(), with_shots(builder()));
    d.ok("ui.panel.show", json!({"panel": "Effects"}));
    let seq = d.exec("sequence.inspect", json!({}));
    let clip = seq["video"][0]["items"][0]["clip"].as_u64().unwrap_or_else(|| panic!("no clip: {seq}"));
    d.exec("timeline.select", json!({"clips": [clip]}));
    d.exec("effects.apply", json!({"clips": [clip], "effect": "gaussian_blur"}));
    d.exec("presets.save", json!({"clip": clip, "name": NAME, "keyframes": "none"}));
    assert!(d.listed(), "the preset is saved");
    let undo = d.app().session.history.undo.len();
    assert!(undo > 0, "an edit to take back");
    let project = d.app().session.project.clone();
    let status = d.app().ui.status.clone();

    d.choose_delete();
    assert!(d.has(DELETE) && d.has(CANCEL), "Delete Preset asks first: {:?}", d.ids("effects.deletePreset"));
    save_shot(&mut d, 4, "delete-preset-question.png");
    assert!(d.listed(), "nothing is deleted before the answer");
    assert_eq!(d.app().ui.status, status, "nothing is reported before the answer");
    // screen readers name the answers by their visible labels
    let named = |d: &mut Driver, id: &str| d.find_element(id).and_then(|e| e["label"].as_str().map(str::to_owned)).unwrap_or_default();
    assert!(named(&mut d, DELETE).starts_with("Delete"), "{}", named(&mut d, DELETE));
    assert!(named(&mut d, CANCEL).starts_with("Cancel"), "{}", named(&mut d, CANCEL));

    d.click(CANCEL);
    assert!(!d.has(DELETE), "Cancel closes the question");
    assert!(d.listed(), "Cancel keeps the preset");

    for key in ["Escape", "Enter"] {
        d.choose_delete();
        assert!(d.has(DELETE), "Delete Preset asks again");
        d.ok("ui.key", json!({"key": key}));
        d.frames(2);
        assert!(!d.has(DELETE), "{key} closes the question");
        assert!(d.listed(), "{key} keeps the preset");
    }
    assert_eq!(d.app().ui.status, status, "a kept preset reports nothing");

    d.choose_delete();
    d.click(DELETE);
    assert!(!d.has(DELETE), "Delete closes the question");
    assert!(!d.listed(), "Delete removes the preset");
    let said = d.app().ui.status.clone();
    assert!(said.contains("Deleted") && said.contains(NAME), "the status line names the deleted preset: {said:?}");

    assert_eq!(d.app().session.history.undo.len(), undo, "the undo steps stay as they were");
    assert!(*d.app().session.project == *project, "the project does not change");
}
