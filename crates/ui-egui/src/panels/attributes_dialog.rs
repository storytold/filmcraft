//! The rows of Edit ▸ Paste Attributes… and Remove Attributes…: the attributes in categories, each category with a
//! check box over all of its attributes.

use craft::behavior::{ColumnWidth, Mixed};
use craft::ui::choice::Checkbox;
use craft::ui::contract::{Bind, Props as _, Show as _, ShowContainer as _};
use craft::ui::layout::GridFit;
use craft::ui::layout_components::{Grid, Stack};
use craft::ui::patterns::form_dialogs::{DialogFields, Param, ParamKind};
use filmcraft_engine::{EditorState, Session};
use filmcraft_project::{TrackItem, TrackKind};
use serde_json::{Map, Value, json};

use crate::FilmcraftApp;

pub(super) const PASTE: &str = "edit.pasteAttributes";
pub(super) const REMOVE: &str = "edit.removeAttributes";

/// Whether Paste or Remove Attributes, which answered `answer`, skipped clips on locked tracks. No other command of
/// these dialogs counts them.
pub(super) fn left_locked_clips(answer: &Value) -> bool {
    answer["skippedLocked"].as_u64().is_some_and(|clips| clips > 0)
}

/// The tick that keeps the choice for the next pastes.
const SKIP: &str = "skipUntilCopy";
/// Before the id of an effect the clip has, in its tick's key.
const EFFECT: &str = "effect.";
/// Before the name of a category, in its check box's key.
const CATEGORY: &str = "category.";

/// The ticks that are part of a fixed effect, with the parameters the command takes for each.
const MOTION: [(&str, &[&str]); 5] = [
    ("position", &["position"]),
    ("scale", &["scale", "scale_width", "uniform_scale"]),
    ("rotation", &["rotation"]),
    ("anchor", &["anchor"]),
    ("antiFlicker", &["anti_flicker"]),
];
const OPACITY: [(&str, &[&str]); 3] = [("opacity", &["opacity"]), ("blend", &["blend"]), (MASKS, &["masks"])];
const MASKS: &str = "opacityMasks";
/// The ticks the command takes under their own name.
const PLAIN: [&str; 6] = ["timeRemapping", "volume", "channelVolume", "panner", "label", "markers"];

fn video() -> [(&'static str, &'static str); 9] {
    [
        ("position", tl!("Position")),
        ("scale", tl!("Scale")),
        ("rotation", tl!("Rotation")),
        ("anchor", tl!("Anchor Point")),
        ("antiFlicker", tl!("Anti-flicker Filter")),
        ("opacity", tl!("Opacity")),
        ("blend", tl!("Blend Mode")),
        (MASKS, tl!("Masks")),
        ("timeRemapping", tl!("Time Remapping")),
    ]
}
fn audio() -> [(&'static str, &'static str); 3] {
    [("volume", tl!("Volume")), ("channelVolume", tl!("Channel Volume")), ("panner", tl!("Panner"))]
}
fn clip() -> [(&'static str, &'static str); 2] {
    [("label", tl!("Label Color")), ("markers", tl!("Markers"))]
}

/// The values the dialog of `command` opens with and what its rows need to know: the copied clips' attributes (Paste)
/// or the selected clips' (Remove). Only attributes those clips have are offered.
pub(super) fn defaults(app: &FilmcraftApp, command: &str) -> (Value, Value) {
    let s = &app.session;
    let sequence = s.active_sequence();
    let selected = || s.state.selection.iter().filter_map(|c| sequence?.find_item(*c));
    let clips: Vec<(TrackKind, &TrackItem)> = if command == PASTE {
        pasted_from(&s.state)
    } else {
        selected().map(|(track, it)| (sequence.and_then(|q| q.track(track)).map(|t| t.kind).unwrap_or_default(), it)).collect()
    };
    let mut fields = Map::new();
    // not the effects Essential Sound manages, which the commands leave alone
    let mut effects: Vec<(&str, &str)> = Vec::new();
    for (kind, it) in &clips {
        let listed = match kind {
            TrackKind::Video => &video()[..],
            TrackKind::Audio => &audio()[..],
        };
        for (key, _) in listed {
            if *key != MASKS || it.effect("opacity").is_some_and(|e| !e.masks.is_empty()) {
                fields.insert((*key).to_owned(), json!(true));
            }
        }
        for def in it.effects.iter().filter(|e| filmcraft_engine::clip_ops::is_attribute_effect(e)).filter_map(|e| e.def()) {
            if !effects.iter().any(|(id, _)| *id == def.id) {
                effects.push((def.id, def.name));
                fields.insert(format!("{EFFECT}{}", def.id), json!(true));
            }
        }
        if !it.markers.is_empty() {
            fields.insert("markers".into(), json!(false));
        }
    }
    let mut info = json!({"effects": effects});
    if command == PASTE {
        fields.insert("label".into(), json!(false));
        fields.insert("keyframes".into(), json!("maintain"));
        fields.insert(SKIP.into(), json!(false));
        info["copied"] = copied(s);
        info["from"] = json!(clips.first().map(|(_, it)| it.name.as_str()).unwrap_or_default());
        // a clip and its linked sound are one clip
        let mut named: Vec<&TrackItem> = Vec::new();
        for (_, it) in selected() {
            if it.link.is_none() || !named.iter().any(|n| n.link == it.link) {
                named.push(it);
            }
        }
        info["to"] = match named[..] {
            [one] => json!(one.name),
            _ => json!(tlf!("{n} clips", n = named.len())),
        };
    }
    (Value::Object(fields), info)
}

/// Which copy is on the clipboard, to tell one made while the window is open. Each project counts its own.
pub(super) fn copied(s: &Session) -> Value {
    json!([s.document_epoch, s.state.clipboard_copies])
}

/// The copied clips the command pastes from: the first picture and the first sound.
fn pasted_from(state: &EditorState) -> Vec<(TrackKind, &TrackItem)> {
    [TrackKind::Video, TrackKind::Audio].into_iter().filter_map(|kind| state.clipboard.iter().find(|c| c.0 == kind).map(|c| (kind, &c.2))).collect()
}

/// The rows of `command`'s dialog.
pub(super) fn rows(command: &str, info: &Value, fields: &DialogFields) -> Vec<Param> {
    let mut rows = Vec::new();
    if command == PASTE {
        for (key, label) in [("from", tl!("From:")), ("to", tl!("To:"))] {
            rows.push(Param::read_only_text(key, label, info[key].as_str().unwrap_or_default().to_owned()));
        }
        let timing = [("maintain", tl!("Maintain Timing")), ("stretch", tl!("Stretch to Fit"))];
        let timing = timing.into_iter().map(|(key, label)| (key.to_owned(), label.into())).collect();
        rows.push(Param::new("keyframes", tl!("Keyframes:"), ParamKind::radio(timing, None)).options_after_caption());
    } else {
        rows.push(Param::read_only_text("hint", "", tl!("Ticked attributes are removed from the selected clips.")));
    }
    let offered = |all: &[(&'static str, &'static str)]| -> Vec<(String, String)> {
        all.iter().filter(|(key, _)| fields.get(key).is_some()).map(|(key, label)| ((*key).to_owned(), (*label).to_owned())).collect()
    };
    let effects = info["effects"].as_array().into_iter().flatten();
    let effects = effects.filter_map(|e| Some((format!("{EFFECT}{}", e[0].as_str()?), crate::i18n::t(e[1].as_str()?).to_owned()))).collect();
    for (name, title, attributes) in [
        ("video", tl!("Video"), offered(&video())),
        ("audio", tl!("Audio"), offered(&audio())),
        ("effects", tl!("Effects"), effects),
        ("clip", tl!("Clip"), offered(&clip())),
    ] {
        if !attributes.is_empty() {
            rows.push(Param::separator(format!("{name}Rule")));
            rows.push(category(name, title, attributes));
        }
    }
    if command == PASTE {
        rows.push(Param::separator("skipRule"));
        rows.push(Param::new(SKIP, tl!("Don't show until next copy"), ParamKind::bool(false)));
    }
    rows
}

/// A category: its check box over the check boxes of its `attributes` (key and label), which keep the values.
fn category(name: &str, title: &'static str, attributes: Vec<(String, String)>) -> Param {
    // the same two columns in every category, inside the dialog's width (`command_forms::CLIP_DIALOG`)
    const COLUMNS: [ColumnWidth; 2] = [ColumnWidth::Fixed(160.0), ColumnWidth::Fixed(160.0)];
    let key = format!("{CATEGORY}{name}");
    let keys: Vec<String> = attributes.iter().map(|(key, _)| key.clone()).collect();
    Param::custom(key.clone(), title, move |ui, fields, cx| {
        let ticked = attributes.iter().filter(|(key, _)| fields.bool(key) == Some(true)).count();
        let all = if ticked == 0 || ticked == attributes.len() { Mixed::Same(ticked > 0) } else { Mixed::Mixed };
        Stack::new()
            .show(ui, |ui, _| {
                let mut check = Checkbox::new(Bind::given(all)).label(title).id_salt(&key);
                if let Some(key) = cx.part_key(&key) {
                    check = check.automation_key(key);
                }
                let head = check.show(ui);
                cx.gesture(&head.events);
                if let Some(on) = head.value() {
                    attributes.iter().for_each(|(key, _)| fields.set(key.clone(), *on));
                }
                Grid::new(&COLUMNS).fit(GridFit::Fixed).indent(1).id_salt(("attributes", &key)).show(ui, |ui, _| {
                    for (key, label) in &attributes {
                        let mut check = Checkbox::new(Bind::given(fields.bool(key).unwrap_or(false))).label(label.clone()).id_salt(key);
                        if let Some(key) = cx.part_key(key) {
                            check = check.automation_key(key);
                        }
                        let out = check.show(ui);
                        cx.gesture(&out.events);
                        if let Some(on) = out.value() {
                            fields.set(key.clone(), *on);
                        }
                    }
                });
                head.response
            })
            .output
    })
    .companions(keys)
    .on_set(set_tick)
    .full_width()
}

/// Set one tick from outside the dialog; a category's sets all of its attributes.
fn set_tick(fields: &mut DialogFields, key: &str, value: Value) -> Result<(), String> {
    let on = value.as_bool().ok_or("Expected true or false")?;
    let Some(name) = key.strip_prefix(CATEGORY) else {
        fields.set(key, on);
        return Ok(());
    };
    let keys: Vec<String> = match name {
        "video" => video().iter().map(|(key, _)| (*key).to_owned()).collect(),
        "audio" => audio().iter().map(|(key, _)| (*key).to_owned()).collect(),
        "clip" => clip().iter().map(|(key, _)| (*key).to_owned()).collect(),
        _ => fields.iter().map(|(key, _)| key.to_owned()).filter(|key| key.starts_with(EFFECT)).collect(),
    };
    for key in keys {
        if fields.get(&key).is_some() {
            fields.set(key, on);
        }
    }
    Ok(())
}

/// Whether the dialog's values ask to keep the choice until the next copy.
pub(super) fn keeps_choice(fields: &DialogFields) -> bool {
    fields.bool(SKIP) == Some(true)
}

/// The parameters of `command` for the dialog's values.
pub(super) fn finish(command: &str, fields: &Value) -> Value {
    let on = |key: &str| fields[key].as_bool().unwrap_or(false);
    // the whole effect when every part of it is ticked, else the parameters of the ticked parts
    let part = |parts: &[(&str, &[&str])]| {
        let ticked: Vec<&str> = parts.iter().filter(|(key, _)| on(key)).flat_map(|(_, params)| params.iter().copied()).collect();
        if parts.iter().all(|(key, _)| on(key)) { json!(true) } else { json!(ticked) }
    };
    let effects: Vec<&str> =
        fields.as_object().into_iter().flatten().filter(|(_, v)| **v == json!(true)).filter_map(|(key, _)| key.strip_prefix(EFFECT)).collect();
    let mut p = json!({"motion": part(&MOTION), "opacity": part(&OPACITY), "effects": effects});
    for key in PLAIN {
        p[key] = json!(on(key));
    }
    if command == PASTE {
        p["scaleTimes"] = json!(fields["keyframes"] == "stretch");
    }
    p
}
