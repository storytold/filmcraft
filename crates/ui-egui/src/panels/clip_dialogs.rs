//! Edit, Clip and File menu command forms.

use craft::behavior::{ColumnKey, ColumnWidth, keyed};
use craft::ui::choice::Checkbox;
use craft::ui::contract::{Bind, CollectionEvent, ColumnKind, ColumnSpec, Props as _, Show as _, ShowCollection as _, ShowContainer as _, ToggleColumn};
use craft::ui::display::{Shade, Text};
use craft::ui::layout_components::Row;
use craft::ui::list::{ListRow, ToggleCell, ToggleState};
use craft::ui::patterns::form_dialogs::{DialogFields, FieldValue, HostedParamDialog, Param, ParamDialog, ParamKind, ParamResult};
use craft::ui::runtime::env::UnitKind;
use craft::ui::style::TypeRole;
use craft::ui::table::Table;
use craft::ui::text::NumberField;
use filmcraft_project::{AudioChannelMap, AudioChannels, ItemKind};
use serde_json::{Value, json};

use super::attributes_dialog;
use super::command_forms::{self, Accepted, FormOwner};
use crate::FilmcraftApp;

/// Dialog title and automation prefix of a command's dialog.
fn meta(command: &str) -> Option<(&'static str, &'static str)> {
    Some(match command {
        "edit.pasteAttributes" => (tl!("Paste Attributes"), "pasteAttributes"),
        "edit.removeAttributes" => (tl!("Remove Attributes"), "removeAttributes"),
        "file.newOfflineFile" => (tl!("New Offline File"), "offlineFile"),
        "clip.nest" => (tl!("Nested Sequence Name"), "nest"),
        "clip.makeSubclip" => (tl!("Make Subclip"), "makeSubclip"),
        "clip.editSubclip" => (tl!("Edit Subclip"), "editSubclip"),
        "clip.audioChannels" => (tl!("Modify Clip: Audio Channels"), "audioChannels"),
        "clip.modifyTimecode" => (tl!("Modify Clip: Timecode"), "timecode"),
        "clip.frameHoldOptions" => (tl!("Frame Hold Options"), "frameHold"),
        "clip.fieldOptions" => (tl!("Field Options"), "fieldOptions"),
        "clip.speedDuration" => (tl!("Clip Speed / Duration"), "speedDuration"),
        "clip.rename" => (tl!("Rename"), "rename"),
        _ => return None,
    })
}

fn formats() -> [(&'static str, &'static str); 4] {
    [("mono", tl!("Mono")), ("stereo", tl!("Stereo")), ("5.1", "5.1"), ("adaptive", tl!("Adaptive"))]
}
fn hold_on() -> [(&'static str, &'static str); 5] {
    [
        ("in", tl!("In Point")),
        ("out", tl!("Out Point")),
        ("playhead", tl!("Playhead")),
        ("sourceTimecode", tl!("Source Timecode")),
        ("sequenceTime", tl!("Sequence Time")),
    ]
}

/// What Clip ▸ Rename… renames, with its current name: the selected Project item when the Project
/// panel has focus, else the selected Timeline clip (with its linked partners when they are
/// selected too), else the one selected Project item. None when that is ambiguous or empty.
fn rename_target(app: &FilmcraftApp) -> Option<Value> {
    let s = &app.session;
    let item = || match s.state.project_selection[..] {
        [i] => s.project.item(i).map(|it| json!({"item": i.0, "name": it.name})),
        _ => None,
    };
    if app.ui.focused == crate::dock::PanelKind::Project {
        return item();
    }
    let sel = &s.state.selection;
    let Some(&first) = sel.first() else { return item() };
    let q = s.active_sequence()?;
    let (_, it) = q.find_item(first)?;
    // one clip, or one linked picture and its sound
    let one = sel.len() == 1 || (it.link.is_some() && sel.iter().all(|c| q.find_item(*c).is_some_and(|(_, o)| o.link == it.link)));
    one.then(|| json!({"clips": sel.iter().map(|c| c.0).collect::<Vec<_>>(), "name": it.name}))
}

/// Menu / shortcut entry points without params open a dialog. Returns None for other ids.
pub fn route(app: &mut FilmcraftApp, ctx: &egui::Context, id: &str, params: &Value) -> Option<Result<Value, String>> {
    if params.as_object().is_some_and(|m| !m.is_empty()) {
        return None;
    }
    // Save All on a never-saved project asks where to save, like Save
    if id == "file.saveAll" && app.session.path.is_none() {
        return Some(app.file_dialog(ctx, "file.save", params));
    }
    meta(id)?;
    if id == "clip.rename" && rename_target(app).is_none() {
        let e = tl!("Select one clip (or a linked clip) in the Timeline, or one item in the Project panel, to rename").to_string();
        app.ui.status = e.clone();
        return Some(Err(e));
    }
    if let Err(e) = filmcraft_engine::find_command(id).map_or(Ok(()), |c| (c.enabled)(&app.session)) {
        app.ui.status = e.clone();
        return Some(Err(e));
    }
    // "Don't show until next copy": paste the choice kept for the copied clip
    if id == attributes_dialog::PASTE
        && let Some(choice) = app.session.state.attribute_choice.clone()
    {
        let pasted = app.session.execute(id, choice).map_err(|e| e.to_string());
        app.ui.status = match &pasted {
            Ok(_) => tl!("Attributes pasted with the last choice. Copy a clip to choose again.").to_string(),
            Err(e) => e.clone(),
        };
        return Some(pasted);
    }
    let (values, info) = defaults(app, id);
    let (title, key) = meta(id)?;
    let mut fields = fields_from_json(&values);
    prepare_fields(id, &info, &mut fields);
    let command = id.to_owned();
    let form_command = command.clone();
    let form_info = info.clone();
    let form = HostedParamDialog::command(ctx, key, fields, move |fields| {
        // Nest and Rename open with their name ready to type over (production focused it); the others open with
        // nothing focused, as the root says.
        let typed_in = matches!(form_command.as_str(), "clip.nest" | "clip.rename");
        let refused = fields.text(DURATION_ERROR).is_some_and(|text| !text.is_empty());
        let dialog = ParamDialog::command(key, title, params_for(&form_command, &form_info, fields));
        let dialog = if form_command == attributes_dialog::PASTE { dialog.ok_label(tl!("Paste").into()) } else { dialog };
        dialog.ok_enabled(!refused).values(Bind::bound(fields)).opens_on_field(typed_in).shaped(command_forms::width(command_forms::CLIP_DIALOG))
    });
    Some(command_forms::open(app, ctx, form, Box::new(Owner { command, info })))
}

/// The field Speed/Duration keeps its refused duration's reason in: a row of its own under Duration while it is set.
const DURATION_ERROR: &str = "durationError";

/// Initial parameters (and display info) of a command's dialog.
fn defaults(app: &FilmcraftApp, id: &str) -> (Value, Value) {
    let s = &app.session;
    match id {
        attributes_dialog::PASTE | attributes_dialog::REMOVE => attributes_dialog::defaults(app, id),
        "file.newOfflineFile" => {
            let st = s.active_sequence().map(|q| q.settings.clone()).unwrap_or_default();
            (
                json!({"fileName": "Offline.mov", "name": "", "tapeName": "", "description": "", "video": true, "audio": true, "width": st.width, "height": st.height,
                    "fps": st.frame_rate.as_f64(), "timecode": "00:00:00:00", "seconds": 10.0}),
                Value::Null,
            )
        }
        "clip.nest" => (json!({"name": filmcraft_engine::commands::next_nested_name(s)}), Value::Null),
        "clip.rename" => (rename_target(app).unwrap_or(Value::Null), Value::Null),
        "clip.makeSubclip" => {
            let clip = s.state.selection.first().filter(|_| app.ui.focused == crate::dock::PanelKind::Timeline);
            // A selected clip that cannot be subclipped (a nest, title or adjustment layer) leaves
            // the dialog on the Source monitor's clip, as without a Timeline selection.
            let timeline = clip.map(|id| json!({"clip": id.0})).and_then(|p| filmcraft_engine::clip_ops::subclip_defaults(s, &p).map(|d| (p, d)));
            let (mut params, defaults) =
                timeline.unwrap_or_else(|| (json!({}), filmcraft_engine::clip_ops::subclip_defaults(s, &json!({})).unwrap_or_else(|| json!({}))));
            params["name"] = defaults["name"].clone();
            params["startFrame"] = defaults["startFrame"].clone();
            params["endFrame"] = defaults["endFrame"].clone();
            params["restrictTrims"] = json!(true);
            (params, defaults)
        }
        "clip.editSubclip" => {
            let sub = s.state.project_selection.iter().find_map(|i| s.project.item(*i).filter(|it| matches!(it.kind, ItemKind::Subclip { .. })));
            let Some(it) = sub else { return (json!({}), Value::Null) };
            let ItemKind::Subclip { parent, range, restrict_trims } = &it.kind else { return (json!({}), Value::Null) };
            // the frames clip.editSubclip reads: those of the media the chain of subclips ends in
            let rate = s.project.item_rate(*parent);
            (
                json!({"item": it.id.0, "startFrame": rate.frame_at(range.start), "endFrame": rate.frame_at(range.end()), "restrictTrims": restrict_trims, "convertToMaster": false}),
                json!({"name": it.name, "fps": rate.as_f64()}),
            )
        }
        "clip.audioChannels" => {
            let item = s.state.project_selection.iter().find_map(|i| s.project.item(*i).and_then(|it| it.as_media()).filter(|m| m.info.has_audio()));
            match item {
                Some(m) => {
                    let (n, unset) = filmcraft_engine::clip_ops::item_audio_channels(m);
                    let map = m.interpret.audio_channels.clone().unwrap_or(unset);
                    (json!({"format": format_name(map.format), "count": map.clips.len(), "clips": map.clips}), json!({"channels": n, "items": true}))
                }
                None => {
                    let (n, played) = filmcraft_engine::clip_ops::selected_clip_channels(s).unwrap_or((2, vec![0, 1]));
                    (json!({"channels": played}), json!({"channels": n, "items": false}))
                }
            }
        }
        "clip.modifyTimecode" => {
            let it = s.state.project_selection.iter().find_map(|i| s.project.item(*i).and_then(|it| Some((it, it.as_media()?))));
            let (tc, tape) = it
                .map(|(it, m)| {
                    let f = m.info.start_timecode.unwrap_or(0);
                    (
                        filmcraft_time::format_timecode_frames(f, m.frame_rate(), m.info.drop_frame_timecode),
                        it.metadata.get("Tape Name").cloned().unwrap_or_default(),
                    )
                })
                .unwrap_or_else(|| ("00:00:00:00".into(), String::new()));
            (json!({"timecode": tc, "tapeName": tape}), Value::Null)
        }
        "clip.frameHoldOptions" => {
            let it = s.active_sequence().and_then(|q| s.state.selection.iter().find_map(|c| q.find_item(*c).map(|x| x.1.clone())));
            let enabled = it.as_ref().is_none_or(|i| i.frame_hold.is_some());
            let hold_filters = it.as_ref().is_some_and(|i| i.hold_filters);
            let tc = it
                .as_ref()
                .map(|i| {
                    // the frames clip.frameHoldOptions reads: a subclip's are its media's
                    let rate = s.project.item_rate(i.item);
                    filmcraft_time::format_timecode_frames(rate.frame_at(i.frame_hold.unwrap_or(i.source_in)), rate, false)
                })
                .unwrap_or_else(|| "00:00:00:00".into());
            (json!({"enabled": enabled, "holdOn": "in", "timecode": tc, "holdFilters": hold_filters}), Value::Null)
        }
        "clip.fieldOptions" => (json!({"reverseFieldDominance": false, "processing": "none"}), Value::Null),
        "clip.speedDuration" => {
            // the first selected clip's current speed; its duration at that speed for the readout
            let q = s.active_sequence();
            let it = q.and_then(|q| s.state.selection.iter().find_map(|c| q.find_item(*c).map(|x| x.1.clone())));
            let fps = q.map(|q| q.settings.frame_rate.as_f64()).unwrap_or(24.0);
            let speed = it.as_ref().map_or(1.0, |i| i.speed);
            let interp = it.as_ref().map_or(filmcraft_project::TimeInterpolation::default(), |i| i.time_interpolation);
            let maintain_pitch = it.as_ref().is_some_and(|i| i.maintain_pitch);
            let rate = filmcraft_time::FrameRate::from_f64(if fps.is_finite() && fps > 0.0 { fps } else { 24.0 });
            let duration = it.as_ref().map_or(0, |i| i.duration.0);
            let duration_text = filmcraft_time::format_timecode_frames(rate.frame_at(filmcraft_time::Tick(duration)).max(1), rate, false);
            (
                json!({"speed": shown_percent(speed), "duration": duration_text, "reverse": speed < 0.0 || it.as_ref().is_some_and(|i| i.reverse), "maintainPitch": maintain_pitch, "ripple": false, "interpolation": interp.name()}),
                // the setting the checkbox starts at: sent on OK only when changed, so a selection whose
                // clips differ keeps each clip's own setting unless the checkbox is used
                json!({"duration": it.as_ref().map_or(0, |i| i.duration.0), "speed": speed.abs(), "fps": fps, "maintainPitch": maintain_pitch}),
            )
        }
        _ => (json!({}), Value::Null),
    }
}

fn format_name(f: AudioChannels) -> &'static str {
    match f {
        AudioChannels::Mono => "mono",
        AudioChannels::Stereo => "stereo",
        AudioChannels::Surround51 => "5.1",
        AudioChannels::Adaptive => "adaptive",
    }
}

fn format_of(name: &str) -> AudioChannels {
    match name {
        "mono" => AudioChannels::Mono,
        "5.1" => AudioChannels::Surround51,
        "adaptive" => AudioChannels::Adaptive,
        _ => AudioChannels::Stereo,
    }
}

fn fields_from_json(value: &Value) -> DialogFields {
    let mut fields = DialogFields::new();
    if let Some(map) = value.as_object() {
        for (key, value) in map {
            let field = match value {
                Value::Bool(v) => FieldValue::Bool(*v),
                Value::Number(v) if v.as_i64().is_some() => FieldValue::Int(v.as_i64().unwrap_or_default()),
                Value::Number(v) => FieldValue::Number(v.as_f64().unwrap_or_default()),
                Value::String(v) => FieldValue::Text(v.clone()),
                _ => FieldValue::Json(value.clone()),
            };
            fields.set(key.clone(), field);
        }
    }
    fields
}

fn prepare_fields(command: &str, info: &Value, fields: &mut DialogFields) {
    if command == "clip.audioChannels" && !info["items"].as_bool().unwrap_or(false) {
        let selected = fields.list("channels").map(|v| v.into_owned()).unwrap_or_default();
        for c in 0..info["channels"].as_u64().unwrap_or(2).max(2) {
            fields.set(format!("channel.{c}"), selected.iter().any(|v| matches!(v, FieldValue::Int(i) if *i == c as i64)));
        }
    }
}

fn bool_row(key: impl Into<String>, label: impl Into<craft::ui::runtime::env::Label>) -> Param {
    Param::new(key, label, ParamKind::bool(false))
}
fn text_row(key: &str, label: &str) -> Param {
    Param::new(key, label.to_owned(), ParamKind::text(""))
}
fn radio(key: &str, label: &str, choices: impl IntoIterator<Item = (String, String)>) -> Param {
    Param::new(key, label.to_owned(), ParamKind::radio(choices.into_iter().map(|(k, l)| (k, l.into())).collect(), None))
}
fn choices<const N: usize>(items: [(&str, &str); N]) -> Vec<(String, String)> {
    items.into_iter().map(|(k, l)| (k.to_owned(), l.to_owned())).collect()
}

fn frames_row(key: &str, label: &str, fps: f64) -> Param {
    let key_owned = key.to_owned();
    let name = label.to_owned();
    Param::custom(key, label.to_owned(), move |ui, fields, cx| {
        let value = Some(fields.int(&key_owned).unwrap_or(0) as f64);
        let mut field = NumberField::new(name.clone(), Bind::given(value)).range(0.0..=(i64::MAX / 4) as f64).unit_kind(UnitKind::Frames).unit(tl!("fr"));
        if let Some(key) = cx.part_key(&key_owned) {
            field = field.automation_key(key);
        }
        let shown = ui.horizontal(|ui| {
            let out = field.show(ui);
            let next = out.edit.events.landed().copied().flatten();
            let n = next.or(value).unwrap_or(0.0) as i64;
            let rate = filmcraft_time::FrameRate::from_f64(if fps.is_finite() && fps > 0.0 { fps } else { 24.0 });
            Text::new(filmcraft_time::format_timecode_frames(n, rate, false)).role(TypeRole::Mono).shade(Shade::Muted).show(ui);
            cx.gesture(&out.edit.events);
            (out.edit.response, next)
        });
        if let Some(value) = shown.inner.1 {
            fields.set(key_owned.clone(), value as i64);
        }
        shown.inner.0
    })
    .on_set(|fields, key, value| {
        let n = value.as_i64().ok_or_else(|| "Expected an integer".to_string())?;
        fields.set(key, n);
        Ok(())
    })
}

fn contains_row() -> Param {
    Param::custom("contains", tl!("Contains:"), |ui, fields, cx| {
        // A check box shows its own text beside its caption only in a row (a field's lone control takes none).
        Row::new()
            .show(ui, |ui, _| {
                for (key, label) in [("video", tl!("Video")), ("audio", tl!("Audio"))] {
                    let value = fields.bool(key).unwrap_or(true);
                    let mut check = Checkbox::new(Bind::given(value)).label(label).id_salt(key);
                    if let Some(key) = cx.part_key(key) {
                        check = check.automation_key(key);
                    }
                    let out = check.show(ui);
                    cx.gesture(&out.events);
                    if let Some(on) = out.value() {
                        fields.set(key, *on);
                    }
                }
            })
            .output
    })
    .companions(["video", "audio"])
}

fn clips_row(channels: u16) -> Param {
    Param::custom("clips", tl!("Media Source Channels"), move |ui, fields, cx| {
        let value = fields.get("clips").and_then(|v| serde_json::to_value(v).ok()).unwrap_or_else(|| json!([]));
        let mut clips: Vec<Vec<u16>> = serde_json::from_value(value).unwrap_or_default();
        let keys: Vec<usize> = (0..clips.len()).collect();
        let source = keyed(&keys, |key: &usize| *key).with_toggled(|key, column| column.position().is_some_and(|c| clips[*key].contains(&(c as u16))));
        let mut columns = vec![ColumnSpec::new(ColumnKey::new("clip"), "", ColumnWidth::Content)];
        for c in 0..channels {
            // A channel's column is as wide as its header ("Ch. 1"), not a bare toggle's width.
            let header = tlf!("Ch. {n}", n = c + 1);
            columns.push(ColumnSpec::new(ColumnKey::index(c as u32), header, ColumnWidth::Content).kind(ColumnKind::Toggle(ToggleColumn::default())));
        }
        // The dialog's body scrolls; the matrix takes the height of its rows inside it.
        let mut table = Table::new(tl!("Media Source Channels"), columns).natural_height(true);
        if let Some(key) = cx.part_key("clips") {
            table = table.automation_key(key);
        }
        let out = table.show_items(ui, &source, &mut |key, icx| {
            let mut row = ListRow::new(tlf!("Clip {n}", n = *key + 1)).cells(icx.cells()).in_label_column();
            for c in 0..channels {
                let on = clips[*key].contains(&c);
                row = row.toggle(ToggleCell::check(ColumnKey::index(c as u32), ToggleState::of(on), format!("{} {{row}}", tlf!("Ch. {n}", n = c + 1))));
            }
            row
        });
        drop(source);
        for event in &out.events {
            if let CollectionEvent::Toggle(edit) = event
                && let Some(cell) = edit.landed()
                && let Some(c) = cell.column.position()
                && let Some(row) = clips.get_mut(cell.key)
            {
                let c = c as u16;
                row.retain(|x| *x != c);
                if cell.on {
                    row.push(c);
                    row.sort_unstable();
                }
            }
        }
        if out.response.changed() || out.events.iter().any(|e| matches!(e, CollectionEvent::Toggle(_))) {
            fields.set("clips", FieldValue::Json(json!(clips)));
        }
        out.response
    })
}

fn params_for(command: &str, info: &Value, fields: &DialogFields) -> Vec<Param> {
    let mut p = Vec::new();
    match command {
        attributes_dialog::PASTE | attributes_dialog::REMOVE => p = attributes_dialog::rows(command, info, fields),
        "file.newOfflineFile" => {
            for (k, l) in [("fileName", tl!("File Name:")), ("name", tl!("Clip Name:")), ("tapeName", tl!("Tape Name:")), ("description", tl!("Description:"))]
            {
                p.push(text_row(k, l));
            }
            p.push(contains_row());
            for (k, l) in [("width", tl!("Width:")), ("height", tl!("Height:"))] {
                p.push(Param::new(k, l, ParamKind::int(Some(16), Some(16384), 1920)).unit(UnitKind::Pixels).enabled_when("video", true));
            }
            p.push(
                Param::number("fps", tl!("Frame Rate:"), 24.0, 1.0, 3)
                    .bounds(Some(1.0), Some(240.0))
                    .unit(UnitKind::FramesPerSecond)
                    .enabled_when("video", true),
            );
            p.push(text_row("timecode", tl!("Media Start:")));
            // Production's duration moved by whole seconds (its drag's default speed), so it read "10 s".
            p.push(Param::number("seconds", tl!("Duration:"), 10.0, 1.0, 2).bounds(Some(0.05), Some(86400.0)).unit(UnitKind::Seconds));
        }
        "clip.nest" | "clip.rename" => p.push(text_row("name", tl!("Name:")).select_on_focus()),
        "clip.makeSubclip" | "clip.editSubclip" => {
            if command == "clip.makeSubclip" {
                p.push(text_row("name", tl!("Name:")));
            } else {
                p.push(Param::read_only_text("subclip", tl!("Subclip:"), info["name"].as_str().unwrap_or_default().to_owned()));
            }
            let fps = info["fps"].as_f64().unwrap_or(24.0);
            p.push(frames_row("startFrame", tl!("Start:"), fps));
            p.push(frames_row("endFrame", tl!("End:"), fps));
            p.push(bool_row("restrictTrims", tl!("Restrict Trims To Subclip Boundaries")));
            if command == "clip.editSubclip" {
                p.push(bool_row("convertToMaster", tl!("Convert to Master Clip")));
            }
        }
        "clip.audioChannels" => {
            let n = info["channels"].as_u64().unwrap_or(2).max(1) as u16;
            if info["items"].as_bool().unwrap_or(false) {
                p.push(radio("format", tl!("Clip Channel Format:"), choices(formats())).options_after_caption());
                p.push(Param::new("count", tl!("Number of Audio Clips:"), ParamKind::int(Some(1), Some(n as i64), 1)));
                // Production headed the matrix and set it under the heading, across the form.
                p.push(Param::section(tl!("Media Source Channels")));
                p.push(clips_row(n).full_width());
            } else {
                p.push(Param::read_only_text("channelsHint", "", tl!("Source channels the selected audio clips play:")));
                for c in 0..n.max(2) {
                    let row = bool_row(format!("channel.{c}"), tlf!("Ch. {n}", n = c + 1));
                    p.push(if c == 0 { row } else { row.beside_previous() });
                }
            }
        }
        "clip.modifyTimecode" => {
            p.push(text_row("timecode", tl!("Set Timecode:")));
            p.push(text_row("tapeName", tl!("Tape Name:")));
            p.push(bool_row("reset", tl!("Use the file's timecode")));
        }
        "clip.frameHoldOptions" => {
            p.push(bool_row("enabled", tl!("Hold On")));
            p.push(radio("holdOn", "", choices(hold_on())).enabled_when("enabled", true));
            p.push(text_row("timecode", tl!("Timecode:")).visible_when_in("holdOn", ["sourceTimecode", "sequenceTime"]).enabled_when("enabled", true));
            p.push(bool_row("holdFilters", tl!("Hold Filters")).enabled_when("enabled", true));
        }
        "clip.fieldOptions" => {
            p.push(bool_row("reverseFieldDominance", tl!("Reverse Field Dominance")));
            p.push(radio(
                "processing",
                tl!("Processing Options"),
                choices([("none", tl!("None")), ("alwaysDeinterlace", tl!("Always Deinterlace")), ("flickerRemoval", tl!("Flicker Removal"))]),
            ));
        }
        "clip.speedDuration" => {
            p.push(Param::number("speed", tl!("Speed:"), 100.0, 1.0, 2).bounds(Some(0.01), Some(100000.0)).unit(UnitKind::Percent));
            p.push(text_row("duration", tl!("Duration:")));
            // Production wrote why a duration is refused on one line under its row, across the dialog.
            if fields.text(DURATION_ERROR).is_some_and(|text| !text.is_empty()) {
                p.push(
                    Param::custom(DURATION_ERROR, "", |ui, fields, _| {
                        let text = fields.text(DURATION_ERROR).unwrap_or_default().to_owned();
                        Text::new(text).tone(craft::theme::variant::Tone::Bad).automation_key("speedDuration.error").show(ui)
                    })
                    .full_width(),
                );
            }
            for (k, l) in
                [("reverse", tl!("Reverse Speed")), ("maintainPitch", tl!("Maintain Audio Pitch")), ("ripple", tl!("Ripple Edit, Shifting Trailing Clips"))]
            {
                p.push(bool_row(k, l));
            }
            p.push(radio(
                "interpolation",
                tl!("Time Interpolation"),
                filmcraft_project::TimeInterpolation::ALL.into_iter().map(|m| (m.name().to_owned(), crate::i18n::t(m.label()).to_string())),
            ));
        }
        _ => {}
    }
    p
}

struct Owner {
    command: String,
    info: Value,
}
impl FormOwner for Owner {
    fn edited(&mut self, _app: &mut FilmcraftApp, form: &mut HostedParamDialog, keys: &[String]) {
        if self.command == "clip.audioChannels" && self.info["items"].as_bool().unwrap_or(false) {
            let n = self.info["channels"].as_u64().unwrap_or(2).max(1) as u16;
            if keys.iter().any(|k| k == "format") {
                let format = form.fields().text("format").unwrap_or("stereo");
                let clips = AudioChannelMap::for_format(format_of(format), n).clips;
                form.set_field("count", FieldValue::Int(clips.len() as i64));
                form.set_field("clips", FieldValue::Json(json!(clips)));
            } else if keys.iter().any(|k| k == "count") {
                let count = form.fields().int("count").unwrap_or(1).clamp(1, n as i64) as usize;
                let value = form.fields().get("clips").and_then(|v| serde_json::to_value(v).ok()).unwrap_or_else(|| json!([]));
                let mut clips: Vec<Vec<u16>> = serde_json::from_value(value).unwrap_or_default();
                while clips.len() < count {
                    clips.push(vec![(clips.len() as u16).min(n - 1)]);
                }
                clips.truncate(count);
                form.set_field("clips", FieldValue::Json(json!(clips)));
            }
        }
        if self.command == "clip.speedDuration" {
            let fps = self.info["fps"].as_f64().unwrap_or(24.0);
            let rate = filmcraft_time::FrameRate::from_f64(if fps.is_finite() && fps > 0.0 { fps } else { 24.0 });
            let span = self.info["duration"].as_i64().unwrap_or(0) as f64 * self.info["speed"].as_f64().unwrap_or(1.0);
            if keys.iter().any(|k| k == "speed") {
                let speed = form.fields().number("speed").unwrap_or(100.0) / 100.0;
                let ticks = filmcraft_time::Tick((span / speed).round() as i64);
                form.set_field("duration", FieldValue::Text(filmcraft_time::format_timecode_frames(rate.frame_at(ticks).max(1), rate, false)));
                form.set_field(DURATION_ERROR, FieldValue::Text(String::new()));
            } else if keys.iter().any(|k| k == "duration") {
                if let Some(speed) = speed_for_duration(&self.info, form.fields().text("duration").unwrap_or_default()) {
                    form.set_field("speed", FieldValue::Number(speed));
                    form.set_field(DURATION_ERROR, FieldValue::Text(String::new()));
                } else {
                    // Production wrote the error on one line under the Duration row, across the dialog, with OK off.
                    form.set_field(DURATION_ERROR, FieldValue::Text(tl!("Enter a positive duration within the supported speed range.").into()));
                }
            }
        }
    }
    fn accept(&mut self, app: &mut FilmcraftApp, ctx: &egui::Context, result: &ParamResult) -> Accepted {
        let value = serde_json::to_value(&result.fields).unwrap_or(Value::Null);
        let params = finish(&self.command, &value, &self.info);
        match app.session.execute(&self.command, params.clone()) {
            Ok(_) => {
                result.remember(ctx);
                if self.command == attributes_dialog::PASTE
                    && attributes_dialog::keeps_choice(&result.fields)
                    && self.info["copied"] == attributes_dialog::copied(&app.session)
                {
                    app.session.state.attribute_choice = Some(params);
                }
                Accepted::Close
            }
            Err(e) => Accepted::Refused(e.to_string()),
        }
    }
}

/// The speed, as a percentage, that a Duration edit to `text` works out for the clip in `info`; None for a
/// duration that is not a positive timecode or gives a speed outside the supported range.
fn speed_for_duration(info: &Value, text: &str) -> Option<f64> {
    let fps = info["fps"].as_f64().unwrap_or(24.0);
    let rate = filmcraft_time::FrameRate::from_f64(if fps.is_finite() && fps > 0.0 { fps } else { 24.0 });
    let span = info["duration"].as_i64().unwrap_or(0) as f64 * info["speed"].as_f64().unwrap_or(1.0);
    filmcraft_time::parse_timecode(text, rate, false, 0)
        .ok()
        .filter(|f| *f > 0)
        .map(|f| rate.tick_of(f))
        .filter(|t| t.0 > 0)
        .map(|t| span * 100.0 / t.0 as f64)
        .filter(|s| s.is_finite() && (0.01..=100000.0).contains(s))
}

/// The Speed field's seed: the clip's speed as a percentage, to the 2 decimals the field shows.
fn shown_percent(speed: f64) -> f64 {
    (speed.abs() * 100.0 * 100.0).round() / 100.0
}

/// The Duration field's seed: the clip's duration in `info` as timecode at its frame rate, as `defaults` shows it.
fn shown_duration(info: &Value) -> String {
    let fps = info["fps"].as_f64().unwrap_or(24.0);
    let rate = filmcraft_time::FrameRate::from_f64(if fps.is_finite() && fps > 0.0 { fps } else { 24.0 });
    let duration = filmcraft_time::Tick(info["duration"].as_i64().unwrap_or(0));
    filmcraft_time::format_timecode_frames(rate.frame_at(duration).max(1), rate, false)
}

/// Speed/Duration seeds Speed with the first clip's speed rounded to 2 decimals; with Speed and
/// Duration both left as seeded, the exact speed goes back, so OK without a change keeps the
/// clip's speed and length. A Duration edit keeps the speed it worked out, even when that rounds
/// to the seed.
fn keep_exact_speed(m: &mut serde_json::Map<String, Value>, info: &Value) {
    let Some(exact) = info["speed"].as_f64().filter(|s| s.is_finite()) else {
        return;
    };
    let speed_as_seeded = m.get("speed").and_then(Value::as_f64).is_some_and(|v| (v - shown_percent(exact)).abs() < 1e-9);
    let duration_as_seeded = m.get("duration").and_then(Value::as_str).is_some_and(|d| d == shown_duration(info));
    if speed_as_seeded && duration_as_seeded {
        m.insert("speed".into(), json!(exact.abs() * 100.0));
    }
}

/// The parameters sent on OK (dialog-only fields dropped or converted).
fn finish(command: &str, fields: &Value, info: &Value) -> Value {
    let mut p = fields.clone();
    match command {
        attributes_dialog::PASTE | attributes_dialog::REMOVE => return attributes_dialog::finish(command, fields),
        "clip.makeSubclip" if p["clip"].is_number() => {
            // Confirm against the media rate displayed when the dialog opened. Untouched fields
            // keep their exact opening ticks, including ranges shorter than one media frame.
            if let Some(fields) = p.as_object_mut() {
                let rate = filmcraft_time::FrameRate { num: info["rateNum"].as_i64().unwrap_or(24), den: info["rateDen"].as_i64().unwrap_or(1) };
                for (key, ticks) in [("startFrame", "start"), ("endFrame", "end")] {
                    if let Some(value) = fields.remove(key) {
                        if value == info[key] {
                            fields.insert(ticks.into(), info[ticks].clone());
                        } else if let Some(frame) = value.as_i64() {
                            fields.insert(ticks.into(), json!(rate.tick_of(frame).0));
                        }
                    }
                }
            }
        }
        "clip.audioChannels" => {
            if let Some(m) = p.as_object_mut() {
                let mut channels: Vec<(usize, bool)> =
                    m.keys().filter_map(|key| key.strip_prefix("channel.")?.parse().ok().map(|index| (index, false))).collect();
                if !channels.is_empty() {
                    for (index, selected) in &mut channels {
                        *selected = m.remove(&format!("channel.{index}")).and_then(|value| value.as_bool()).unwrap_or(false);
                    }
                    channels.sort_unstable_by_key(|(index, _)| *index);
                    m.insert("channels".into(), json!(channels.into_iter().filter_map(|(index, selected)| selected.then_some(index)).collect::<Vec<_>>()));
                }
                m.remove("count");
            }
        }
        "clip.speedDuration" => {
            if let Some(m) = p.as_object_mut() {
                keep_exact_speed(m, info);
                m.remove("duration");
                m.remove(DURATION_ERROR);
                // Maintain Audio Pitch is sent only when the checkbox changed: left out, every
                // selected clip keeps its own setting
                if m.get("maintainPitch") == info.get("maintainPitch") {
                    m.remove("maintainPitch");
                }
            }
        }
        "file.newOfflineFile" if p["name"].as_str().is_some_and(str::is_empty) => {
            p.as_object_mut().map(|m| m.remove("name"));
        }
        "clip.modifyTimecode" if p["reset"].as_bool() == Some(true) => {
            p.as_object_mut().map(|m| m.remove("timecode"));
        }
        // the timecode field only applies to Source Timecode / Sequence Time
        "clip.frameHoldOptions" if !matches!(p["holdOn"].as_str(), Some("sourceTimecode" | "sequenceTime")) => {
            p.as_object_mut().map(|m| m.remove("timecode"));
        }
        _ => {}
    }
    p
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn timeline_subclip_confirms_exact_opening_ticks_and_interprets_edits_at_the_displayed_rate() {
        let fields = json!({"clip": 1, "startFrame": 0, "endFrame": 0});
        let info = json!({"startFrame": 0, "endFrame": 0, "start": 0, "end": filmcraft_time::FrameRate::FPS_60.tick_of(1).0,
            "rateNum": 24, "rateDen": 1});
        let untouched = finish("clip.makeSubclip", &fields, &info);
        assert_eq!(untouched["end"], info["end"]);
        let mut edited = fields;
        edited["endFrame"] = json!(48);
        let confirmed = finish("clip.makeSubclip", &edited, &info);
        assert_eq!(confirmed["end"], filmcraft_time::FrameRate::FPS_24.tick_of(48).0);
        assert!(!confirmed.as_object().unwrap().contains_key("endFrame"));
    }

    /// Speed/Duration seeds Maintain Audio Pitch from the first selected clip; pressing OK without
    /// touching it must not overwrite the other clips' settings (#1684).
    #[test]
    fn speed_duration_sends_maintain_pitch_only_when_the_checkbox_changed() {
        use craft::ui::patterns::form_dialogs::{DialogFields, FieldValue};

        let mut fields = DialogFields::from_pairs([
            ("speed", FieldValue::Number(200.0)),
            ("duration", FieldValue::Text("00:00:05:00".into())),
            ("reverse", FieldValue::Bool(false)),
            ("maintainPitch", FieldValue::Bool(false)),
            ("ripple", FieldValue::Bool(false)),
        ]);
        let mut info = json!({"maintainPitch": false});
        let p = finish("clip.speedDuration", &serde_json::to_value(&fields).unwrap(), &info);
        assert!(p.get("maintainPitch").is_none(), "unchanged: left out, {p}");
        assert!(p.get("duration").is_none());
        assert_eq!(p["speed"], json!(200.0));
        fields.set("maintainPitch", true);
        assert_eq!(finish("clip.speedDuration", &serde_json::to_value(&fields).unwrap(), &info)["maintainPitch"], json!(true), "turned on: sent");
        info["maintainPitch"] = json!(true);
        fields.set("maintainPitch", false);
        assert_eq!(finish("clip.speedDuration", &serde_json::to_value(&fields).unwrap(), &info)["maintainPitch"], json!(false), "turned off: sent");
        // filled without the dialog's defaults (an agent's `ui.set`): sent as given
        info = Value::Null;
        assert_eq!(finish("clip.speedDuration", &serde_json::to_value(&fields).unwrap(), &info)["maintainPitch"], json!(false));
    }

    /// Speed/Duration shows the speed to 2 decimals; OK without a change must send the clip's
    /// exact speed, not the rounded text.
    #[test]
    fn speed_duration_ok_without_a_change_keeps_the_exact_speed() {
        use craft::ui::patterns::form_dialogs::{DialogFields, FieldValue};

        let exact = 131.0 / 96.0;
        // a 4 s clip at 24 fps
        let info = json!({"speed": exact, "maintainPitch": false, "fps": 24.0, "duration": filmcraft_time::FrameRate::FPS_24.tick_of(96).0});
        let shown = shown_percent(exact);
        assert!((shown / 100.0 - exact).abs() > 1e-9, "the field shows a rounded speed");
        let mut fields = DialogFields::from_pairs([
            ("speed", FieldValue::Number(shown)),
            ("duration", FieldValue::Text("00:00:04:00".into())),
            ("reverse", FieldValue::Bool(false)),
            ("maintainPitch", FieldValue::Bool(false)),
            ("ripple", FieldValue::Bool(false)),
        ]);
        let p = finish("clip.speedDuration", &serde_json::to_value(&fields).unwrap(), &info);
        let sent = p["speed"].as_f64().unwrap() / 100.0;
        assert!((sent - exact).abs() < 1e-12, "unchanged: the exact speed goes back, sent {sent}");
        // an edited Speed is sent as typed
        fields.set("speed", 150.0);
        assert_eq!(finish("clip.speedDuration", &serde_json::to_value(&fields).unwrap(), &info)["speed"], json!(150.0));
        // a Duration edit whose worked-out speed rounds to the seed keeps that speed, not the clip's:
        // 25 000 frames at 25 001/25 000 show 100.00 %, and 25 001 frames work out 100 %
        let exact = 25_001.0 / 25_000.0;
        let rate = filmcraft_time::FrameRate::FPS_24;
        let info = json!({"speed": exact, "maintainPitch": false, "fps": 24.0, "duration": rate.tick_of(25_000).0});
        let longer = filmcraft_time::format_timecode_frames(25_001, rate, false);
        let worked_out = speed_for_duration(&info, &longer).unwrap();
        assert!((worked_out - shown_percent(exact)).abs() < 1e-9, "the worked-out speed {worked_out} rounds to the seed");
        fields.set("speed", worked_out);
        fields.set("duration", FieldValue::Text(longer));
        let sent = finish("clip.speedDuration", &serde_json::to_value(&fields).unwrap(), &info)["speed"].as_f64().unwrap();
        assert!((sent - worked_out).abs() < 1e-12, "the Duration edit is kept: sent {sent}, worked out {worked_out}");
    }

    /// Asserts that every undoable engine command that `opens` says opens a dialog of `table` (run
    /// with no parameters) can be bound to a key, unless `except` names it with a reason (#2024).
    /// The registry is walked instead of listing ids, so a command added to the table later is
    /// checked as well. Non-undoable commands (views such as Properties) stay out of the shortcut
    /// editor by design, so they are not checked.
    pub(crate) fn assert_dialog_commands_bindable(table: &str, opens: impl Fn(&str) -> bool, except: &[&str]) {
        let bindable = filmcraft_engine::Session::default().shortcuts.commands();
        let checked: Vec<&str> =
            filmcraft_engine::command_specs().iter().filter(|c| c.journal && opens(c.id) && !except.contains(&c.id)).map(|c| c.id).collect();
        assert!(!checked.is_empty(), "{table}: no command was checked");
        let missing: Vec<&str> = checked.into_iter().filter(|id| !bindable.iter().any(|b| b.id == *id)).collect();
        assert!(
            missing.is_empty(),
            "{table}: {missing:?} open their dialog when run without parameters, so they must be bindable (mark the parameters the engine defaults as optional)"
        );
        for id in except {
            assert!(opens(id), "{table}: {id} is excepted but no longer opens a dialog here");
        }
    }

    #[test]
    fn every_command_with_a_clip_dialog_can_be_bound() {
        assert_dialog_commands_bindable("clip_dialogs::meta", |id| meta(id).is_some(), &[]);
    }
}
