//! Markers ▸ Add Colored Marker: a key bound to one color's command adds a marker of that color
//! where Add Marker would (the Timeline's sequence, or the Source clip when Source has focus),
//! and the menu shows the color's name from Settings ▸ Labels.

use crate::support::{Drive, Launch, driver};
use filmcraft_project::{ItemId, Label};
use filmcraft_ui_egui::FilmcraftApp;
use filmcraft_ui_egui::menu_model;
use serde_json::json;

driver!(Driver);

impl Driver {
    fn new() -> Self {
        Self::demo()
    }

    /// Bind `keys` to `command`; the runtime keymap takes the change on the next frame.
    fn bind(&mut self, command: &str, keys: &str) {
        self.exec("shortcuts.set", json!({"command": command, "keys": keys}));
        self.frames(2);
    }

    fn key(&mut self, key: &str) {
        self.ok("ui.key", json!({"key": key}));
        self.frames(3);
    }

    fn focus(&mut self, panel: &str) {
        self.ok("ui.set", json!({"focused": panel}));
        self.frames(2);
    }

    fn app(&self) -> &FilmcraftApp {
        self.harness.state()
    }
}

#[test]
fn a_bound_color_key_adds_its_marker_at_the_playhead_and_undo_takes_it_away() {
    let mut d = Driver::new();
    d.bind("markers.add.mango", "Shift+F9");
    let playhead = d.app().session.sequence_rate().tick_of(40);
    d.exec("playhead.set", json!({"time": playhead.0}));
    d.focus("Timeline");
    let before = d.app().session.active_sequence().unwrap().markers.clone();
    d.key("Shift+F9");
    let after = d.app().session.active_sequence().unwrap().markers.clone();
    assert_eq!(after.len(), before.len() + 1, "the key adds one marker");
    let added = after.iter().find(|m| !before.iter().any(|b| b.id == m.id)).unwrap();
    assert_eq!(added.color, Label::Mango);
    assert_eq!(added.start, d.app().session.playhead());
    d.exec("edit.undo", json!({}));
    assert_eq!(d.app().session.active_sequence().unwrap().markers, before, "Undo takes it away");
}

/// On a marker's frame a color key opens that marker's Edit Marker dialog, as M does, instead of
/// stacking a second marker there.
#[test]
fn a_bound_color_key_on_a_marker_opens_its_dialog_like_add_marker() {
    let mut d = Driver::new();
    d.bind("markers.add.mango", "Shift+F9");
    let existing = d.exec("markers.add", json!({"frame": 30}))["marker"].as_u64().unwrap();
    let at = d.app().session.active_sequence().unwrap().markers.iter().find(|m| m.id.0 == existing).unwrap().start;
    d.harness.state_mut().session.set_playhead(at);
    d.focus("Timeline");
    let before = d.app().session.active_sequence().unwrap().markers.clone();
    d.key("Shift+F9");
    assert_eq!(d.app().ui.marker_properties.as_ref().map(|m| m.marker), Some(existing), "the marker's dialog opens");
    assert_eq!(d.app().session.active_sequence().unwrap().markers, before, "no second marker");
    // a color command refuses a `color` of its own there too, instead of opening the dialog
    d.harness.state_mut().ui.marker_properties = None;
    d.frames(2);
    let reply = d.call("ui.menu.invoke", json!({"id": "markers.add.mango", "params": {"color": "Blue"}}));
    d.frames(2);
    assert_ne!(reply["ok"], json!(true), "{reply}");
    assert!(d.app().ui.marker_properties.is_none(), "no dialog");
    assert_eq!(d.app().session.active_sequence().unwrap().markers, before, "no marker");
}

#[test]
fn a_bound_color_key_marks_the_source_clip_when_source_has_focus() {
    let mut d = Driver::new();
    d.bind("markers.add.teal", "Shift+F9");
    d.exec("source.open", json!({"item": 5}));
    d.focus("Source");
    let sequence = d.app().session.active_sequence().unwrap().clone();
    let source_markers = |d: &Driver| filmcraft_engine::clip_ops::source_view(&d.app().session, ItemId(5)).unwrap().markers;
    let before = source_markers(&d);
    d.key("Shift+F9");
    let after = source_markers(&d);
    assert_eq!(after.len(), before.len() + 1, "the Source clip gets the marker");
    assert!(after.iter().any(|m| m.color == Label::Teal && !before.iter().any(|b| b.id == m.id)));
    assert_eq!(d.app().session.active_sequence().unwrap(), &sequence, "the sequence does not");
}

#[test]
fn the_add_colored_marker_menu_shows_label_names_from_settings() {
    let mut d = Driver::new();
    let item = |d: &Driver| {
        menu_model::list(&menu_model::build(d.app())).into_iter().find(|i| i.id == "markers.add.rose").expect("Markers ▸ Add Colored Marker ▸ Rose")
    };
    let built_in = item(&d);
    assert_eq!(built_in.path.first().map(String::as_str), Some("Markers"));
    d.harness.state_mut().session.prefs.labels.colors.get_mut("rose").unwrap().name = "Hero shot".into();
    let renamed = item(&d);
    assert_ne!(renamed.label, built_in.label);
    assert!(renamed.label.contains("Hero shot"), "{}", renamed.label);
}

/// A label name the user set is shown as typed, even when it happens to be a word the menu's
/// language would translate; a built-in preset's name is still translated while that preset is selected.
#[test]
fn a_renamed_label_shows_as_typed_in_a_translated_menu() {
    use filmcraft_ui_egui::i18n::{I18N, code_lang};
    let mut d = Driver::new();
    let german = code_lang("de").unwrap_or_else(|| panic!("de is offered"));
    assert_ne!(I18N.t(german, "Music"), "Music", "the test needs a name the German catalog translates");
    d.exec("prefs.set", json!({"key": "general.interfaceLanguage", "value": "de"}));
    d.frames(2);
    d.harness.state_mut().session.prefs.labels.colors.get_mut("rose").unwrap().name = "Music".into();
    let items = menu_model::list(&menu_model::build(d.app()));
    for id in ["markers.add.rose", "edit.label.rose"] {
        let item = items.iter().find(|i| i.id == id).unwrap();
        assert_eq!(item.label, "Music", "{id}");
    }
    // "Music" typed on Blue under the default preset is as typed too, though "Roles" gives Blue that name
    d.harness.state_mut().session.prefs.labels.colors.get_mut("blue").unwrap().name = "Music".into();
    let items = menu_model::list(&menu_model::build(d.app()));
    for id in ["markers.add.blue", "edit.label.blue"] {
        let item = items.iter().find(|i| i.id == id).unwrap();
        assert_eq!(item.label, "Music", "{id}");
    }
    // with the "Roles" preset selected, its name for Blue is one FilmCraft ships, so it is translated
    let roles = filmcraft_engine::settings::LabelPreset::builtins().into_iter().find(|p| p.name == "Roles").expect("the Roles preset ships");
    roles.apply(&mut d.harness.state_mut().session.prefs.labels);
    let items = menu_model::list(&menu_model::build(d.app()));
    for id in ["markers.add.blue", "edit.label.blue"] {
        let item = items.iter().find(|i| i.id == id).unwrap();
        assert_eq!(item.label, I18N.t(german, "Music"), "{id}");
        assert_ne!(item.label, "Music", "{id}");
    }
}
