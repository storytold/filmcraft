//! Markers ▸ Add Colored Marker ▸ <color>: one Add Marker command per marker color, so each
//! color can have a key of its own in Edit ▸ Keyboard Shortcuts (a binding names a command, not
//! its parameters). They ship unbound.
//!
//! Each runs `markers.add` with its color filled in, so it adds where Add Marker adds (the active
//! sequence at the playhead, or the open Source clip with `target: "source"`), takes the same
//! other parameters, and is one Undo step. The menus and the Keyboard Shortcuts list show the
//! color's name from Settings ▸ Labels.

use filmcraft_project::Label;
use serde_json::{Value, json};

use crate::commands::{CommandSpec, NamedKeys, always, bad};
use crate::{Result, Session};

/// The id prefix; the rest is the label's built-in name in lowercase (`markers.add.rose`).
pub const PREFIX: &str = "markers.add.";

const PARAMS: &str = r#"{"target":"program|source"?,"time":ticks?|"frame":i64?|"seconds":f64?|"timecode":str? (on the program; a Source monitor marker takes only `time`),"name":str?,"comment":str?,"author":str?,"durationFrames":i64?}"#;

macro_rules! color_cmd {
    ($id:literal, $label:literal, $l:expr) => {
        CommandSpec {
            id: $id,
            label: $label,
            menu: &["Markers", "Add Colored Marker"],
            shortcut: None,
            params: PARAMS,
            enabled: always,
            run: |s, p| add(s, p, $l),
            journal: true,
            named: NamedKeys::NONE,
        }
    };
}

fn commands() -> Vec<CommandSpec> {
    vec![
        color_cmd!("markers.add.violet", "Add Violet Marker", Label::Violet),
        color_cmd!("markers.add.iris", "Add Iris Marker", Label::Iris),
        color_cmd!("markers.add.caribbean", "Add Caribbean Marker", Label::Caribbean),
        color_cmd!("markers.add.lavender", "Add Lavender Marker", Label::Lavender),
        color_cmd!("markers.add.cerulean", "Add Cerulean Marker", Label::Cerulean),
        color_cmd!("markers.add.forest", "Add Forest Marker", Label::Forest),
        color_cmd!("markers.add.rose", "Add Rose Marker", Label::Rose),
        color_cmd!("markers.add.mango", "Add Mango Marker", Label::Mango),
        color_cmd!("markers.add.purple", "Add Purple Marker", Label::Purple),
        color_cmd!("markers.add.blue", "Add Blue Marker", Label::Blue),
        color_cmd!("markers.add.teal", "Add Teal Marker", Label::Teal),
        color_cmd!("markers.add.magenta", "Add Magenta Marker", Label::Magenta),
        color_cmd!("markers.add.tan", "Add Tan Marker", Label::Tan),
        color_cmd!("markers.add.green", "Add Green Marker", Label::Green),
        color_cmd!("markers.add.brown", "Add Brown Marker", Label::Brown),
        color_cmd!("markers.add.yellow", "Add Yellow Marker", Label::Yellow),
    ]
}

/// Put the commands into the registry after the Add Marker commands (the registry order is the
/// menu order, and Add Range Marker stays right after Add Marker), or at the end if those are
/// missing.
pub(crate) fn insert(v: &mut Vec<CommandSpec>) {
    let after = |id: &str| v.iter().position(|c| c.id == id).map(|i| i + 1);
    let at = after("markers.addRangeInOut").or_else(|| after("markers.add")).unwrap_or(v.len());
    v.splice(at..at, commands());
}

/// The marker color an Add Colored Marker command id adds.
pub fn color_of(id: &str) -> Option<Label> {
    id.strip_prefix(PREFIX).and_then(Label::from_name)
}

/// What the Keyboard Shortcuts list calls command `id`: for an Add Colored Marker command whose
/// label the user renamed in Settings ▸ Labels, that name; `None` for every other command.
pub fn shortcut_label(s: &Session, id: &str) -> Option<String> {
    let l = color_of(id)?;
    let name = s.prefs.labels.name(l);
    (name != l.name()).then(|| format!("Add {name} Marker"))
}

fn add(s: &mut Session, p: &Value, color: Label) -> Result<Value> {
    let id = format!("{PREFIX}{}", crate::settings::label_id(color));
    let mut params = match p {
        Value::Null => json!({}),
        Value::Object(_) => p.clone(),
        _ => return Err(bad(&id, "parameters must be an object")),
    };
    if params.get("color").is_some_and(|c| !c.is_null()) {
        return Err(bad(&id, "this command adds its own color; use markers.add to choose one"));
    }
    params["color"] = json!(color.name());
    let add_marker = crate::commands::find("markers.add").ok_or_else(|| bad(&id, "Add Marker is not available"))?;
    (add_marker.run)(s, &params)
}

#[cfg(test)]
mod tests {
    use filmcraft_project::{ItemId, Label, MarkerId};
    use serde_json::json;

    use super::{PREFIX, color_of};
    use crate::Session;

    fn demo() -> Session {
        let mut s = Session::default();
        s.execute("file.openDemoProject", json!({})).unwrap();
        s
    }

    fn color_ids() -> Vec<&'static str> {
        crate::command_specs().iter().map(|c| c.id).filter(|id| id.starts_with(PREFIX)).collect()
    }

    #[test]
    fn every_marker_color_has_a_command_that_adds_its_color_at_the_playhead_and_undoes() {
        let ids = color_ids();
        for l in Label::ALL {
            assert!(ids.iter().any(|id| color_of(id) == Some(l)), "no Add Colored Marker command for {l:?}");
        }
        let mut s = demo();
        let playhead = s.sequence_rate().tick_of(37);
        for id in ids {
            s.set_playhead(playhead);
            let before = s.active_sequence().unwrap().markers.clone();
            let marker = MarkerId(s.execute(id, json!({})).unwrap()["marker"].as_u64().unwrap());
            let after = &s.active_sequence().unwrap().markers;
            assert_eq!(after.len(), before.len() + 1, "{id}");
            let m = after.iter().find(|m| m.id == marker).unwrap();
            assert_eq!(Some(m.color), color_of(id), "{id}");
            assert_eq!(m.custom_color, None, "{id}");
            assert_eq!(m.start, s.playhead(), "{id}");
            s.execute("edit.undo", json!({})).unwrap();
            assert_eq!(s.active_sequence().unwrap().markers, before, "{id}: Undo takes the marker away");
        }
    }

    #[test]
    fn a_color_command_adds_to_the_source_clip_like_add_marker() {
        let mut s = demo();
        s.execute("source.open", json!({"item": 5})).unwrap();
        let sequence = s.active_sequence().unwrap().clone();
        let before = crate::clip_ops::source_view(&s, ItemId(5)).unwrap().markers;
        let marker = MarkerId(s.execute("markers.add.teal", json!({"target": "source"})).unwrap()["marker"].as_u64().unwrap());
        let after = crate::clip_ops::source_view(&s, ItemId(5)).unwrap().markers;
        assert_eq!(after.len(), before.len() + 1);
        assert_eq!(after.iter().find(|m| m.id == marker).map(|m| m.color), Some(Label::Teal));
        assert_eq!(s.active_sequence().unwrap(), &sequence, "the sequence's markers stay as they were");
    }

    #[test]
    fn color_commands_ship_unbound_and_bind_like_any_command() {
        let mut s = demo();
        for preset in crate::shortcuts::BUILTIN_PRESETS {
            s.shortcuts.load_preset(preset).unwrap();
            for id in color_ids() {
                assert!(s.shortcuts.for_command(id).is_empty(), "{id} has a key in {preset}");
            }
        }
        let listed = s.execute("shortcuts.list", json!({"query": "markers.add.rose"})).unwrap();
        assert!(listed.as_array().unwrap().iter().any(|row| row["id"] == "markers.add.rose"), "Keyboard Shortcuts lists it");
        s.execute("shortcuts.set", json!({"command": "markers.add.rose", "keys": "Alt+Shift+R"})).unwrap();
        let bound = s.execute("shortcuts.resolve", json!({"keys": "Alt+Shift+R"})).unwrap();
        assert_eq!(bound["command"], "markers.add.rose");
    }

    #[test]
    fn keyboard_shortcuts_list_the_label_name_from_settings() {
        let mut s = demo();
        let label = |s: &mut Session| s.execute("shortcuts.get", json!({"command": "markers.add.rose"})).unwrap()["label"].as_str().unwrap().to_string();
        let built_in = label(&mut s);
        s.prefs.labels.colors.get_mut("rose").unwrap().name = "Hero shot".into();
        let renamed = label(&mut s);
        assert_ne!(renamed, built_in);
        assert!(renamed.contains("Hero shot"), "{renamed}");
        let found = s.execute("shortcuts.list", json!({"query": "hero shot"})).unwrap();
        assert!(found.as_array().unwrap().iter().any(|row| row["id"] == "markers.add.rose"), "a search finds it by its new name");
        // a name outside ASCII matches in either case
        s.prefs.labels.colors.get_mut("rose").unwrap().name = "Équipe".into();
        let found = s.execute("shortcuts.list", json!({"query": "équipe"})).unwrap();
        assert!(found.as_array().unwrap().iter().any(|row| row["id"] == "markers.add.rose"), "a search finds \"Équipe\" as \"équipe\"");
    }
}
