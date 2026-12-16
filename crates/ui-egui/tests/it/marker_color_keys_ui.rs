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

/// Every swatch and title of `nodes`, nested ones included.
fn swatches(nodes: &[craft::menu::Node], out: &mut Vec<(String, Option<craft::theme::Srgba>)>) {
    for node in nodes {
        match node {
            craft::menu::Node::Item(item) => out.push((item.command.id.clone(), item.swatch)),
            craft::menu::Node::Submenu { children, .. } => swatches(children, out),
            _ => {}
        }
    }
}

fn luminance(c: craft::theme::Srgba) -> f32 {
    0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b
}

/// Markers ▸ Add Colored Marker offers the eight marker colours by their plain names, in bright swatches of their own:
/// Settings ▸ Labels names and colours clip labels, not markers.
#[test]
fn the_add_colored_marker_menu_offers_eight_plainly_named_bright_marker_colours() {
    let mut d = Driver::new();
    let entries = |d: &Driver| menu_model::list(&menu_model::build(d.app())).into_iter().filter(|i| i.id.starts_with("markers.add.")).collect::<Vec<_>>();
    let names: Vec<String> = entries(&d).into_iter().map(|i| i.label).collect();
    assert_eq!(names, ["Red", "Orange", "Yellow", "Green", "Cyan", "Blue", "Purple", "Pink"]);
    d.harness.state_mut().session.prefs.labels.colors.get_mut("rose").unwrap().name = "Hero shot".into();
    assert_eq!(
        entries(&d).iter().find(|i| i.id == "markers.add.rose").map(|i| i.label.clone()).as_deref(),
        Some("Red"),
        "a renamed label renames no marker colour"
    );
    let mut shown = Vec::new();
    swatches(&menu_model::build(d.app()).menus.iter().flat_map(|m| m.children.clone()).collect::<Vec<_>>(), &mut shown);
    let swatch = |id: &str| shown.iter().find(|(i, _)| i == id).and_then(|(_, s)| *s).unwrap_or_else(|| panic!("{id} has a swatch"));
    for colour in ["rose", "green", "blue"] {
        let (marker, label) = (swatch(&format!("markers.add.{colour}")), swatch(&format!("edit.label.{colour}")));
        assert!(luminance(marker) > luminance(label), "the {colour} marker swatch is brighter than its clip label's: {marker:?} {label:?}");
    }
}

/// A marker's own colour menu (Label submenu) lists the eight marker colours by name, the marker's checked; an older
/// marker stored as a label outside them checks the colour it shows as.
#[test]
fn a_markers_colour_menu_lists_the_eight_marker_colours_and_checks_the_one_it_shows() {
    let mut d = Driver::new();
    let id = d.exec("markers.add", json!({"frame": 12, "color": "Forest"}))["marker"].as_u64().unwrap();
    let marker = d.app().session.active_sequence().unwrap().markers.iter().find(|m| m.id.0 == id).unwrap().clone();
    let owner = filmcraft_ui_egui::panels::marker_properties::Owner::current(d.app(), false).expect("a sequence");
    let nodes = filmcraft_ui_egui::panels::marker_menu::owned_nodes(d.app(), &marker, owner, "t");
    let Some(craft::menu::Node::Submenu { children, .. }) = nodes.first() else { panic!("the colour submenu comes first") };
    let items: Vec<&craft::menu::Item> = children.iter().map_while(|n| if let craft::menu::Node::Item(i) = n { Some(i) } else { None }).collect();
    let names: Vec<&str> = items.iter().map(|i| i.label.as_str()).collect();
    assert_eq!(names, ["Red", "Orange", "Yellow", "Green", "Cyan", "Blue", "Purple", "Pink"]);
    let checked: Vec<&str> = items.iter().filter(|i| i.kind.checked() == Some(true)).map(|i| i.label.as_str()).collect();
    assert_eq!(checked, ["Green"], "a Forest marker shows, and is checked, as Green");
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
    let item = items.iter().find(|i| i.id == "edit.label.rose").unwrap();
    assert_eq!(item.label, "Music", "edit.label.rose");
    // "Music" typed on Blue under the default preset is as typed too, though "Roles" gives Blue that name
    d.harness.state_mut().session.prefs.labels.colors.get_mut("blue").unwrap().name = "Music".into();
    let items = menu_model::list(&menu_model::build(d.app()));
    let item = items.iter().find(|i| i.id == "edit.label.blue").unwrap();
    assert_eq!(item.label, "Music", "edit.label.blue");
    // with the "Roles" preset selected, its name for Blue is one FilmCraft ships, so it is translated
    let roles = filmcraft_engine::settings::LabelPreset::builtins().into_iter().find(|p| p.name == "Roles").expect("the Roles preset ships");
    roles.apply(&mut d.harness.state_mut().session.prefs.labels);
    let items = menu_model::list(&menu_model::build(d.app()));
    let item = items.iter().find(|i| i.id == "edit.label.blue").unwrap();
    assert_eq!(item.label, I18N.t(german, "Music"), "edit.label.blue");
    assert_ne!(item.label, "Music", "edit.label.blue");
}
