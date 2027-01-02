//! Hosted forms for menu commands. The Color Matte forms add an Eyedropper (`<p>.eyedropper`) that samples the Program
//! monitor and, while picking, Pick center color (`<p>.pickCenter`).

use std::sync::{Arc, Mutex};

use craft::ui::buttons::{Button, ToggleButton};
use craft::ui::contract::{Bind, Outcome as _, Props as _, Show as _};
use craft::ui::display::{Divider, Shade, Text};
use craft::ui::patterns::form_dialogs::{DialogFields, FieldValue, HostedParamDialog, Param, ParamDialog, ParamKind, ParamResult};
use craft::ui::runtime::env::UnitKind;
use craft::ui::value_drag::SliderScale;
use filmcraft_engine::auto_reframe::{ASPECTS, aspect_named, default_name};
use filmcraft_engine::panels::LOG_FIELDS;
use filmcraft_project::{FindOp, Label, find::COLUMNS};
use serde_json::{Value, json};

use super::command_forms::{self, Accepted, ActionDone, FormOwner};
use crate::dock::LayoutExt as _;
use crate::state::{MatteEyedropper, Mode};
use crate::{FilmcraftApp, dock::PanelKind};

/// Dialog title, automation prefix and OK button text of a command's dialog.
pub(crate) fn meta(command: &str) -> Option<(&'static str, &'static str, &'static str)> {
    Some(match command {
        "edit.find" => (tl!("Find"), "find", tl!("Find")),
        "file.newSearchBin" => (tl!("Create Search Bin"), "searchBin", tl!("OK")),
        "project.settings" => (tl!("Project Settings"), "projectSettings", tl!("OK")),
        "file.mediaProperties" => (tl!("Properties"), "properties", tl!("Close")),
        "clip.editOffline" => (tl!("Edit Offline File"), "editOffline", tl!("OK")),
        "clip.sourceSettings" => (tl!("Source Settings"), "sourceSettings", tl!("OK")),
        "clip.editMetadata" => (tl!("Edit Metadata"), "editMetadata", tl!("Apply")),
        "clip.updateMetadata" => (tl!("Update Metadata"), "updateMetadata", tl!("OK")),
        "clip.automateToSequence" => (tl!("Automate To Sequence"), "automate", tl!("OK")),
        "clip.sceneEditDetection" => (tl!("Scene Edit Detection"), "sceneDetect", tl!("Analyze")),
        "sequence.normalizeMixTrack" => (tl!("Normalize Mix Track"), "normalizeMix", tl!("OK")),
        "sequence.simplify" => (tl!("Simplify Sequence"), "simplify", tl!("Simplify")),
        "sequence.autoReframe" => (tl!("Auto Reframe Sequence"), "autoReframe", tl!("OK")),
        "sequence.transcribe" => (tl!("Transcribe Sequence"), "transcribe", tl!("Transcribe")),
        "file.saveAsTemplate" => (tl!("Save as Template"), "saveTemplate", tl!("Save")),
        "markers.addFlashCue" => (tl!("Flash Cue Marker"), "flashCue", tl!("OK")),
        "help.systemCompatibilityReport" => (tl!("System Compatibility Report"), "systemReport", tl!("Close")),
        "file.newColorMatte" => (tl!("New Color Matte"), "colorMatte", tl!("OK")),
        "project.matteColor" => (tl!("Color Matte Color"), "matteColor", tl!("OK")),
        _ => return None,
    })
}

fn dialog_command(id: &str) -> Option<&'static str> {
    Some(match id {
        "file.projectSettings.general" | "file.projectSettings.scratchDisks" | "project.ingestSettings" => "project.settings",
        "edit.find" => "edit.find",
        "file.newSearchBin" => "file.newSearchBin",
        "file.mediaProperties" => "file.mediaProperties",
        "clip.editOffline" => "clip.editOffline",
        "clip.sourceSettings" => "clip.sourceSettings",
        "clip.editMetadata" => "clip.editMetadata",
        "clip.updateMetadata" => "clip.updateMetadata",
        "clip.automateToSequence" => "clip.automateToSequence",
        "clip.sceneEditDetection" => "clip.sceneEditDetection",
        "sequence.normalizeMixTrack" => "sequence.normalizeMixTrack",
        "sequence.simplify" => "sequence.simplify",
        "sequence.autoReframe" => "sequence.autoReframe",
        "sequence.transcribe" => "sequence.transcribe",
        "file.saveAsTemplate" => "file.saveAsTemplate",
        "markers.addFlashCue" => "markers.addFlashCue",
        "file.newColorMatte" => "file.newColorMatte",
        "project.matteColor" => "project.matteColor",
        _ => return None,
    })
}

/// Open a menu dialog for an invocation without parameters.
pub fn route(app: &mut FilmcraftApp, ctx: &egui::Context, id: &str, params: &Value, dialogs: bool) -> Option<Result<Value, String>> {
    let bin = if id == "file.newColorMatte" { super::project::bin_only(params) } else { None };
    if !dialogs || !(params.as_object().is_none_or(|m| m.is_empty()) || bin.is_some()) {
        return None;
    }
    #[cfg(not(target_arch = "wasm32"))]
    if matches!(id, "project.recoveryVersions" | "project.recoveryRetention" | "project.previewCleanup") {
        return Some(super::folder_recovery::open(app, ctx, id));
    }
    let cmd = dialog_command(id)?;
    if let Err(e) = super::menu_commands::enabled(app, id) {
        app.ui.status = e.clone();
        return Some(Err(e));
    }
    match cmd {
        "project.settings" => return Some(super::project_settings::open(app, ctx, id)),
        // Camera raw footage has settings to change (the form below); other footage only says why it has none.
        "clip.sourceSettings" if !app.session.execute(cmd, json!({})).is_ok_and(|info| info["raw"] == true) => {
            super::info_dialogs::open_source_settings(app, ctx);
            return Some(Ok(json!({"dialog": "sourceSettings"})));
        }
        "file.mediaProperties" => {
            return Some(app.session.execute(cmd, json!({})).map_err(|e| e.to_string()).map(|v| {
                super::info_dialogs::open_properties(app, ctx, &v);
                json!({"dialog": "properties"})
            }));
        }
        _ => {}
    }
    let (values, info) = match defaults(app, cmd, bin) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    let (title, key, ok) = meta(cmd)?;
    let mut fields = DialogFields::new();
    if let Some(map) = values.as_object() {
        for (k, v) in map {
            if cmd == "clip.editMetadata" && matches!(k.as_str(), "epoch" | "revision") {
                continue;
            }
            if matches!(k.as_str(), "rows" | "bin" | "item" | "items" | "sequence") {
                continue;
            }
            if k == "color" {
                let c = v.as_str().and_then(filmcraft_color::parse_hex).unwrap_or([0.0, 0.0, 0.0, 1.0]);
                fields.set(k, FieldValue::Color([c[0], c[1], c[2]]));
            } else if let Ok(value) = serde_json::from_value::<FieldValue>(v.clone()) {
                fields.set(k, value);
            }
        }
    }
    if cmd == "edit.find" {
        for n in 0..2 {
            for k in ["column", "operator", "text"] {
                fields.set(format!("row.{n}.{k}"), values["rows"][n][k].as_str().unwrap_or_default());
            }
        }
        fields.set("match", if values["matchAll"] == false { "any" } else { "all" });
        fields.remove("matchAll");
    }
    let build_info = info.clone();
    let matte = Arc::new(Mutex::new(MatteView::default()));
    let build_matte = Arc::clone(&matte);
    let form = HostedParamDialog::command(ctx, key, fields, move |fields| {
        let rows = params_for(cmd, &build_info, fields, &build_matte);
        let dialog =
            ParamDialog::command(key, title, rows).ok_label(ok.into()).values(Bind::bound(fields)).shaped(command_forms::width(command_forms::MENU_DIALOG));
        if cmd == "edit.find" { dialog.cancel_label(tl!("Done").into()) } else { dialog }
    });
    // a Color Matte form stays open beside the Program monitor, where its Eyedropper samples
    let form = if is_matte_command(cmd) { form.modeless() } else { form };
    Some(command_forms::open(app, ctx, form, Box::new(MenuForm { command: cmd, carried: values, matte, document_epoch: app.session.document_epoch })))
}

fn defaults(app: &mut FilmcraftApp, cmd: &str, bin: Option<Option<u64>>) -> Result<(Value, Value), String> {
    let shown_bin = bin.unwrap_or_else(|| super::project::shown_bin(app));
    let colors = if cmd == "edit.find" { marker_colors(app) } else { vec![] };
    let s = &mut app.session;
    Ok(match cmd {
        "edit.find" => {
            let timeline = app.ui.focused == PanelKind::Timeline && s.active_sequence().is_some();
            let mut rows = match &s.state.find {
                Some(f) if f.scope == "project" => {
                    f.query.rows.iter().map(|r| json!({"column": r.column, "operator": r.op.name(), "text": r.text})).collect::<Vec<_>>()
                }
                _ => vec![],
            };
            while rows.len() < 2 {
                rows.push(json!({"column": "Name", "operator": "contains", "text": ""}));
            }
            let mut info = custom_columns(s);
            info["markerColors"] = json!(colors);
            (
                json!({"scope": if timeline { "timeline" } else { "project" }, "rows": rows, "matchAll": true, "caseSensitive": false, "in": "all", "markerIn": "all", "markerColor": "", "markerKind": ""}),
                info,
            )
        }
        "file.newSearchBin" => (json!({"name": "", "column": "All", "operator": "contains", "text": app.ui.project_panel.main.search}), custom_columns(s)),
        "clip.editOffline" => {
            let mut p = json!({});
            if let Some(it) = s.state.project_selection.first().copied().and_then(|i| s.project.item(i)) {
                p["item"] = json!(it.id.0);
                p["mediaName"] = json!(it.name);
                for (k, key) in filmcraft_engine::project_tools::OFFLINE_FIELDS {
                    p[k] = json!(it.metadata.get(key).cloned().unwrap_or_default());
                }
            }
            (p, Value::Null)
        }
        "clip.sourceSettings" => {
            let info = s.execute("clip.sourceSettings", json!({})).map_err(|e| e.to_string())?;
            (source_settings_params(&info), info)
        }
        "clip.editMetadata" => {
            let ids = &s.state.project_selection;
            if ids.is_empty() {
                return Err(tl!("Select clips in the Project panel.").to_string());
            }
            let mut info = json!({"count":ids.len()});
            let mut values = json!({"items":ids,"epoch":s.document_epoch,"revision":s.revision});
            let clips = ids
                .iter()
                .map(|id| {
                    s.project
                        .item(*id)
                        .filter(|it| matches!(it.kind, filmcraft_project::ItemKind::Media(_) | filmcraft_project::ItemKind::Subclip { .. }))
                        .ok_or_else(|| tl!("Select only media clips or subclips in Project.").to_string())
                })
                .collect::<Result<Vec<_>, _>>()?;
            for key in LOG_FIELDS {
                let mut entries = clips.iter().map(|it| it.metadata.get(key));
                let first = entries.next().flatten();
                info[key] = json!(entries.any(|v| v != first));
                values[key] = json!("");
                values[format!("clear{key}")] = json!(false);
                info["current"][key] = json!(first);
            }
            (values, info)
        }
        "clip.updateMetadata" => (json!({}), json!({"count": s.state.project_selection.len().max(s.state.selection.len())})),
        "clip.automateToSequence" => (
            json!({"ordering":"sort", "placement":"sequentially", "method":"insert", "overlapFrames":30, "stillFrames":150, "videoTransition":true, "audioTransition":true, "ignoreAudio":false, "ignoreVideo":false}),
            json!({"sequence":s.state.active_sequence.and_then(|q| s.project.item(q)).map(|i| i.name.clone()).unwrap_or_default()}),
        ),
        "clip.sceneEditDetection" => (json!({"applyCuts":true,"createSubclips":false,"generateMarkers":false,"sensitivity":50.0}), Value::Null),
        "sequence.normalizeMixTrack" => (json!({"db":0.0}), Value::Null),
        "sequence.simplify" => (
            json!({"name":s.state.active_sequence.and_then(|q| s.project.item(q)).map(|i| tlf!("{name} (Simplified)", name=i.name)).unwrap_or_default(),"removeDisabled":true,"removeEmptyTracks":true,"closeGaps":false,"moveClipsDown":false,"removeVideoEffects":false,"removeAudioEffects":false,"removeText":false,"keep":"both"}),
            Value::Null,
        ),
        "sequence.autoReframe" => {
            let source = s.state.active_sequence.and_then(|q| s.project.item(q)).ok_or("no sequence is open")?;
            (json!({"sequence":source.id.0,"name":default_name(&source.name, ASPECTS[0]),"aspect":ASPECTS[0].ratio(),"motion":"default"}), Value::Null)
        }
        "sequence.transcribe" => (
            json!({"language":"auto","track":"mix","diarize":true}),
            json!({"tracks":s.active_sequence().map(|q| (1..=q.audio_tracks.len()).map(|i| format!("A{i}")).collect::<Vec<_>>()).unwrap_or_default()}),
        ),
        "file.saveAsTemplate" => (json!({"name":s.project.name}), Value::Null),
        "markers.addFlashCue" => (json!({"name":"","comment":""}), Value::Null),
        "file.newColorMatte" => {
            let st = s.active_sequence().map(|q| q.settings.clone()).unwrap_or_default();
            (json!({"color":"#000000","name":"Color Matte","width":st.width,"height":st.height,"seconds":5.0,"bin":shown_bin}), Value::Null)
        }
        "project.matteColor" => {
            let matte = match s.state.project_selection.as_slice() {
                [id] => s.project.item(*id).and_then(|it| match &it.kind {
                    filmcraft_engine::project::ItemKind::Media(m) => match &m.media {
                        filmcraft_engine::project::MediaRef::Generator(filmcraft_media::Generator::ColorMatte { color }) => Some((it.id, *color)),
                        _ => None,
                    },
                    _ => None,
                }),
                _ => None,
            };
            let (id, color) = matte.ok_or("select one Color Matte")?;
            (json!({"item":id.0,"color":filmcraft_color::to_hex(color)}), Value::Null)
        }
        _ => (json!({}), Value::Null),
    })
}

/// The Source Settings form's values for camera raw footage (`clip.sourceSettings`'s description `info`): the item's
/// settings, a custom white balance starting from the file's as-shot one. The form edits the first selected clip only:
/// it shows that clip's values, and applying them to other selected clips would overwrite their own settings.
fn source_settings_params(info: &Value) -> Value {
    let st = &info["settings"];
    let pick = |k: &str, fallback: f64| st[k].as_f64().or_else(|| info["asShot"][k].as_f64()).unwrap_or(fallback);
    let text = |k: &str, fallback: &str| st[k].as_str().unwrap_or(fallback).to_owned();
    json!({
        "items": [info["item"]],
        "whiteBalance": text("whiteBalance", "asShot"),
        "temperature": pick("temperature", 6500.0),
        "tint": pick("tint", 0.0),
        "exposure": st["exposure"].as_f64().unwrap_or(0.0),
        "highlights": text("highlights", "clip"),
        "demosaic": text("demosaic", "high"),
        "output": text("output", "sceneLinearRec709"),
    })
}

/// The Source Settings rows of camera raw footage: white balance (As Shot or a custom temperature and tint), exposure,
/// demosaic quality, notes on highlights and the output colour space, and Reset to As Shot.
fn source_settings_rows(info: &Value) -> Vec<Param> {
    let range = |k: &str, lo: f64, hi: f64| (info["ranges"][k][0].as_f64().unwrap_or(lo), info["ranges"][k][1].as_f64().unwrap_or(hi));
    let (t_lo, t_hi) = range("temperature", 2000.0, 15000.0);
    let (n_lo, n_hi) = range("tint", -150.0, 150.0);
    let (e_lo, e_hi) = range("exposure", -8.0, 8.0);
    let as_shot = info["asShot"]["temperature"].as_f64().zip(info["asShot"]["tint"].as_f64());
    let mut rows = vec![
        Param::read_only_text("pixelFormat", "", info["pixelFormat"].as_str().unwrap_or_default().to_owned()).full_width(),
        Param::section(tl!("White Balance")),
        choice("whiteBalance", tl!("White balance"), &[("asShot", tl!("As Shot")), ("custom", tl!("Custom"))], true),
        Param::number("temperature", tl!("Temperature (K)"), 6500.0, 50.0, 0).bounds(Some(t_lo), Some(t_hi)).visible_when("whiteBalance", "custom"),
        Param::number("tint", tl!("Tint"), 0.0, 1.0, 0).bounds(Some(n_lo), Some(n_hi)).visible_when("whiteBalance", "custom"),
    ];
    if let Some((t, n)) = as_shot {
        rows.push(
            Param::read_only_text("asShotNote", "", tlf!("As shot: {temperature} K, tint {tint}", temperature = t.round(), tint = n.round()))
                .full_width()
                .visible_when("whiteBalance", "asShot"),
        );
    }
    rows.extend([
        Param::section(tl!("Tone")),
        Param::number("exposure", tl!("Exposure (stops)"), 0.0, 0.05, 2).bounds(Some(e_lo), Some(e_hi)),
        Param::read_only_text("highlightsNote", "", tl!("Highlights: clipped (highlight recovery is not available yet)")).full_width(),
        Param::section(tl!("Decode Quality")),
        choice("demosaic", tl!("Demosaic"), &[("high", tl!("High (gradient-corrected)")), ("fast", tl!("Fast (bilinear)"))], true),
        Param::read_only_text("outputNote", "", tl!("Output color space: scene-linear Rec. 709")).full_width(),
        Param::custom("reset", "", move |ui, fields, _| {
            let out = craft::ui::buttons::Button::new(tl!("Reset to As Shot")).automation_key("sourceSettings.reset").show(ui);
            if out.clicks > 0 {
                fields.set("whiteBalance", "asShot");
                fields.set("exposure", 0.0);
                fields.set("demosaic", "high");
                fields.set("highlights", "clip");
                fields.set("output", "sceneLinearRec709");
                if let Some((t, n)) = as_shot {
                    fields.set("temperature", t);
                    fields.set("tint", n);
                }
            }
            out.response
        })
        .full_width(),
    ]);
    rows
}

/// The project's custom metadata columns, which Find and Create Search Bin search beside the built-in ones (#2535).
fn custom_columns(s: &filmcraft_engine::Session) -> Value {
    let custom: Vec<String> = filmcraft_engine::project_panel::all_columns(&s.project)
        .into_iter()
        .filter(|c| !filmcraft_engine::project_panel::BUILTIN_COLUMNS.contains(&c.as_str()))
        .collect();
    json!({ "columns": custom })
}

fn text(key: impl Into<String>, label: &str) -> Param {
    Param::new(key, label.to_owned(), ParamKind::text(""))
}
fn check(key: &str, label: &str) -> Param {
    Param::new(key, label.to_owned(), ParamKind::bool(false))
}
fn choice(key: impl Into<String>, label: &str, options: &[(&str, &str)], radio: bool) -> Param {
    let options = options.iter().map(|(k, label)| ((*k).to_owned(), (*label).to_owned().into())).collect();
    if radio {
        // Production's captioned radio groups stand in a row after their caption.
        Param::new(key, label.to_owned(), ParamKind::radio(options, None)).options_after_caption()
    } else {
        Param::new(key, label.to_owned(), ParamKind::choice(options, None))
    }
}
fn integer(key: &str, label: &str, min: i64, max: i64, unit: UnitKind) -> Param {
    Param::new(key, label.to_owned(), ParamKind::int(Some(min), Some(max), min)).unit(unit)
}

fn params_for(cmd: &str, info: &Value, fields: &DialogFields, matte: &Arc<Mutex<MatteView>>) -> Vec<Param> {
    let custom = info["columns"].as_array().into_iter().flatten().filter_map(Value::as_str);
    let columns: Vec<(&str, &str)> = COLUMNS.iter().copied().chain(custom).map(|c| (c, c)).collect();
    let operators: Vec<(&str, &str)> = FindOp::ALL.iter().map(|o| (o.name(), o.label())).collect();
    match cmd {
        "edit.find" => {
            let mut rows = vec![
                choice("scope", tl!("Find in"), &[("project", tl!("Project")), ("timeline", tl!("Timeline")), ("markers", tl!("Markers"))], true),
                Param::custom("scopeDivider", "", |ui, _, _| Divider::horizontal().show(ui)).full_width(),
            ];
            for n in 0..2 {
                rows.push(choice(format!("row.{n}.column"), "", &columns, false).visible_when("scope", "project"));
                rows.push(choice(format!("row.{n}.operator"), "", &operators, false).visible_when("scope", "project").beside_previous());
                // Production's criterion field has no caption; "Find" stays its accessible name. The first is also the
                // timeline's text, which production captioned "Find:".
                let row = text(format!("row.{n}.text"), tl!("Find"));
                let row = if n == 0 { row.hide_caption_when("scope", "project") } else { row.hide_caption().visible_when("scope", "project") };
                rows.push(row.beside_previous());
            }
            // The Markers scope searches every marker of the project: sequences, source clips and timeline clips.
            rows.push(
                choice("markerIn", tl!("Search"), &[("all", tl!("Names and Comments")), ("name", tl!("Names")), ("comment", tl!("Comments"))], true)
                    .visible_when("scope", "markers"),
            );
            let colors: Vec<(&str, &str)> =
                info["markerColors"].as_array().into_iter().flatten().filter_map(|c| Some((c[0].as_str()?, c[1].as_str()?))).collect();
            rows.push(choice("markerColor", tl!("Color"), &colors, false).visible_when("scope", "markers"));
            let kinds = [
                ("", tl!("Any Kind")),
                ("comment", tl!("Comment")),
                ("chapter", tl!("Chapter")),
                ("segmentation", tl!("Segmentation")),
                ("webLink", tl!("Web Link")),
                ("flashCue", tl!("Flash Cue")),
            ];
            rows.push(choice("markerKind", tl!("Kind"), &kinds, false).visible_when("scope", "markers"));
            rows.push(choice("match", tl!("Match"), &[("all", tl!("All")), ("any", tl!("Any"))], true).visible_when("scope", "project"));
            // Beside Match in the Project scope; on a line of its own in the Markers scope, where Match is hidden.
            rows.push(check("caseSensitive", tl!("Case Sensitive")).visible_when_in("scope", ["project", "markers"]).beside_previous());
            rows.push(
                choice("in", tl!("Search"), &[("all", tl!("Clip Names and Markers")), ("clips", tl!("Clip Names")), ("markers", tl!("Markers"))], true)
                    .visible_when("scope", "timeline"),
            );
            rows
        }
        "file.newSearchBin" => vec![
            text("name", tl!("Name")),
            choice("column", tl!("Search"), &columns, false),
            // Production's operator stood on its own line under the column, uncaptioned, at the form's start (an
            // uncaptioned row's place, UncaptionedRows::Start); "Operator" stays its accessible name.
            choice("operator", tl!("Operator"), &operators, false).hide_caption(),
            text("text", tl!("Find")),
        ],
        "clip.editOffline" => [
            ("mediaName", tl!("Media Name")),
            ("tapeName", tl!("Tape Name")),
            ("description", tl!("Description")),
            ("scene", tl!("Scene")),
            ("shot", tl!("Shot/Take")),
            ("logNote", tl!("Log Note")),
        ]
        .iter()
        .map(|(k, l)| text(*k, l))
        .collect(),
        "clip.editMetadata" => {
            let mut rows = vec![
                Param::content_line("count", tlf!("Editing {count} selected clips. Leave fields blank to keep existing values.", count = info["count"]))
                    .full_width(),
            ];
            for key in LOG_FIELDS {
                let name = crate::i18n::t(key).to_string();
                let label = if info[key] == true { tlf!("{name} (mixed)", name) } else { name.clone() };
                let clear = format!("clear{key}");
                let hint = info["current"][key].as_str().filter(|_| info[key] != true).unwrap_or_default().to_string();
                rows.push(text(key, &label).hint(hint).enabled_when(clear.clone(), false));
                rows.push(check(&clear, &tlf!("Clear {name}", name)).beside_previous());
            }
            rows
        }
        "clip.updateMetadata" => vec![
            Param::content_line("note", tlf!("Write the metadata of the selected clip(s) ({n}) to XMP files next to their media?", n = info["count"])),
            Param::custom("detail", "", |ui, _, _| {
                Text::new(tl!("Existing XMP files written by other applications are left unchanged.")).shade(Shade::Muted).show(ui)
            })
            .full_width(),
        ],
        "clip.automateToSequence" => vec![
            Param::content_line("sequence", tlf!("To {name}", name = info["sequence"].as_str().unwrap_or_default())),
            choice("ordering", tl!("Ordering"), &[("sort", tl!("Sort Order")), ("selection", tl!("Selection Order"))], true),
            choice("placement", tl!("Placement"), &[("sequentially", tl!("Sequentially")), ("unnumberedMarkers", tl!("At Unnumbered Markers"))], true),
            choice("method", tl!("Method"), &[("insert", tl!("Insert Edit")), ("overwrite", tl!("Overwrite Edit"))], true),
            integer("overlapFrames", tl!("Clip Overlap"), 0, 600, UnitKind::Frames),
            integer("stillFrames", tl!("Frames per Still"), 1, 100_000, UnitKind::Frames),
            Param::section(tl!("Transitions")),
            check("audioTransition", tl!("Apply Default Audio Transition")),
            check("videoTransition", tl!("Apply Default Video Transition")),
            Param::section(tl!("Ignore Options")),
            check("ignoreAudio", tl!("Ignore Audio")),
            check("ignoreVideo", tl!("Ignore Video")),
        ],
        "clip.sceneEditDetection" => vec![
            check("applyCuts", tl!("Apply a cut at each detected cut point")),
            check("createSubclips", tl!("Create a bin of subclips from each detected cut point")),
            check("generateMarkers", tl!("Create a clip marker at each detected cut point")),
            Param::new("sensitivity", tl!("Sensitivity"), ParamKind::range(0.0, 100.0, 50.0, SliderScale::Linear)),
        ],
        "sequence.normalizeMixTrack" => {
            vec![Param::number("db", tl!("Normalize Mix Track to"), 0.0, 1.0, 1).bounds(Some(-96.0), Some(24.0)).unit(UnitKind::Decibels)]
        }
        "sequence.simplify" => vec![
            text("name", tl!("Sequence Name")),
            Param::section(tl!("Remove")),
            check("removeDisabled", tl!("Disabled clips")),
            check("removeEmptyTracks", tl!("Empty tracks")),
            check("closeGaps", tl!("Gaps")),
            check("removeVideoEffects", tl!("Video effects")),
            check("removeAudioEffects", tl!("Audio effects")),
            check("removeText", tl!("Text (graphics and captions)")),
            Param::section(tl!("Clips")),
            check("moveClipsDown", tl!("Move clips to the lowest track possible")),
            choice("keep", tl!("Keep"), &[("both", tl!("Video and Audio")), ("video", tl!("Video Only")), ("audio", tl!("Audio Only"))], true),
        ],
        "sequence.autoReframe" => {
            let aspects = ASPECTS.map(|a| (a.ratio(), crate::i18n::t(a.label)));
            let aspects: Vec<(&str, &str)> = aspects.iter().map(|(ratio, label)| (ratio.as_str(), *label)).collect();
            vec![
                text("name", tl!("Sequence Name")),
                choice("aspect", tl!("Target Aspect"), &aspects, false),
                choice(
                    "motion",
                    tl!("Motion Preset"),
                    &[("slower", tl!("Slower Motion")), ("default", tl!("Default")), ("faster", tl!("Faster Motion"))],
                    false,
                ),
            ]
        }
        "sequence.transcribe" => {
            let languages = ["auto", "en", "es", "fr", "de", "it", "pt", "ja", "ko", "zh", "nl", "ru"];
            let languages: Vec<_> = languages.iter().map(|s| (*s, *s)).collect();
            let mut tracks = vec![("mix".to_owned(), tl!("Mix").to_owned())];
            tracks.extend(info["tracks"].as_array().into_iter().flatten().filter_map(Value::as_str).map(|t| (t.to_owned(), tlf!("Audio on track {t}", t))));
            let tracks: Vec<_> = tracks.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
            vec![
                choice("language", tl!("Language"), &languages, false),
                choice("track", tl!("Audio analysis"), &tracks, false),
                check("diarize", tl!("Recognize when different speakers are talking")),
            ]
        }
        "clip.sourceSettings" => source_settings_rows(info),
        "file.saveAsTemplate" => vec![text("name", tl!("Template Name"))],
        "markers.addFlashCue" => vec![text("name", tl!("Name")), text("comment", tl!("Comments"))],
        "file.newColorMatte" | "project.matteColor" => {
            let c = fields.color("color").unwrap_or([0.0; 3]);
            let mut rows = vec![
                Param::new("color", tl!("Color"), ParamKind::color(Some(c))),
                Param::read_only_text("hex", "", filmcraft_color::to_hex([c[0], c[1], c[2], 1.0])).beside_previous(),
                matte_picker_row(meta(cmd).map_or("", |m| m.1), Arc::clone(matte)),
            ];
            if cmd == "file.newColorMatte" {
                rows.extend([
                    text("name", tl!("Name")),
                    integer("width", tl!("Width"), 1, 16384, UnitKind::Pixels),
                    integer("height", tl!("Height"), 1, 16384, UnitKind::Pixels),
                    // By whole seconds, as production's drag moved it ("5 s").
                    Param::number("seconds", tl!("Duration"), 5.0, 1.0, 2).bounds(Some(0.04), Some(36000.0)).unit(UnitKind::Seconds),
                ]);
            }
            rows
        }
        _ => Vec::new(),
    }
}

/// The Find dialog's marker colour choices, as `[value, label]` pairs: any colour, the presets, the project palette,
/// then up to 64 more custom colours that markers use without being in the palette (a full palette doesn't hide them).
fn marker_colors(app: &FilmcraftApp) -> Vec<(String, String)> {
    let palette = super::custom_colors::available(app);
    let used = filmcraft_project::find::markers::custom_colors(&app.session.project, &palette, 64);
    let mut out: Vec<(String, String)> = vec![(String::new(), tl!("Any Color").into())];
    // the value is the colour's stable name; the label is translated, as in the marker menu
    out.extend(Label::ALL.iter().map(|c| (c.name().to_string(), crate::i18n::I18N.t(crate::i18n::lang(), c.name()).to_string())));
    out.extend(palette.into_iter().chain(used).map(|c| (c.hex(), super::custom_colors::name(app, c))));
    out
}

/// Auto Reframe Sequence's name follows the target aspect until it is edited; `carried["name"]` is the one suggested.
fn reframe_name_pass(app: &FilmcraftApp, form: &mut HostedParamDialog, carried: &mut Value) {
    let source = carried["sequence"].as_u64().and_then(|id| app.session.project.item(filmcraft_project::ItemId(id)));
    let aspect = form.fields().text("aspect").and_then(aspect_named);
    let (Some(source), Some(aspect)) = (source, aspect) else { return };
    let suggested = default_name(&source.name, aspect);
    if form.fields().text("name") == carried["name"].as_str() && carried["name"] != suggested {
        form.set_field("name", suggested.clone().into());
        carried["name"] = json!(suggested);
    }
}

struct MenuForm {
    command: &'static str,
    carried: Value,
    /// What the Color Matte picker row shows, kept up to date by `each_pass`.
    matte: Arc<Mutex<MatteView>>,
    /// The document the form was opened in: a Color Matte form of a replaced project is closed unaccepted, as the
    /// replacement can reuse the item ids the form carries.
    document_epoch: u64,
}

/// What a Color Matte form's picker row shows; the form's owner sets it each pass.
#[derive(Clone, Debug, Default)]
struct MatteView {
    /// This form's pick is armed.
    armed: bool,
    /// Why the Program picture cannot be sampled now.
    unavailable: Option<&'static str>,
    /// The Eyedropper button takes the keyboard focus when it next draws and is enabled.
    focus: bool,
    /// The announcement of a sampled color, made on the pass after the color is set, when the form shows it.
    sampled: Option<String>,
}

const MATTE_EYEDROPPER: &str = "matte.eyedropper";
const MATTE_CENTER: &str = "matte.pickCenter";

/// The row of the Color Matte forms: the Eyedropper toggle, while it is armed Pick center color, and a line that says
/// why the picture cannot be sampled or what to do. A click asks the owner (`FormOwner::action`) to arm or sample.
fn matte_picker_row(prefix: &'static str, view: Arc<Mutex<MatteView>>) -> Param {
    Param::custom("eyedropper", "", move |ui, _, cx| {
        let shown = view.lock().map(|mut v| MatteView { focus: std::mem::take(&mut v.focus), ..v.clone() }).unwrap_or_default();
        cx.sampling(shown.armed);
        ui.vertical(|ui| {
            ui.horizontal(|ui| {
                let toggle = ToggleButton::new(tl!("Eyedropper"), Bind::given(shown.armed))
                    .enabled(shown.unavailable.is_none())
                    .automation_key(format!("{prefix}.eyedropper"))
                    .show(ui);
                if shown.focus && shown.unavailable.is_none() {
                    toggle.response().request_focus();
                }
                if toggle.clicks > 0 {
                    cx.request_action(MATTE_EYEDROPPER);
                }
                if shown.armed && Button::new(tl!("Pick center color")).automation_key(format!("{prefix}.pickCenter")).show(ui).clicks > 0 {
                    cx.request_action(MATTE_CENTER);
                }
            });
            if let Some(reason) = shown.unavailable {
                Text::new(reason).shade(Shade::Muted).show(ui);
            } else if shown.armed {
                Text::new(tl!("Click a color in the Program monitor, or press Esc to cancel picking.")).shade(Shade::Muted).show(ui);
            }
        })
        .response
    })
    .full_width()
}

fn is_matte_command(command: &str) -> bool {
    matches!(command, "file.newColorMatte" | "project.matteColor")
}

/// Why the Program picture cannot be sampled now; `None` when it can.
fn matte_picture_unavailable(app: &FilmcraftApp) -> Option<&'static str> {
    if app.ui.fullscreen_program {
        return Some(tl!("Leave Full Screen Program Monitor to sample a color."));
    }
    if super::slip_monitor::active(app) {
        return Some(tl!("Finish the slip edit to sample a color."));
    }
    if !app.session.state.edit_points.is_empty() {
        return Some(tl!("Clear the edit point selection to sample a color."));
    }
    (app.ui.mode != Mode::Edit || app.session.active_sequence().is_none() || (app.ui.program.multicam && !app.session.state.multicam_view.show_preview))
        .then(|| tl!("Show the Program picture to sample a color."))
}

/// A panel maximized in the dock hides the Program monitor docked beside it.
fn matte_program_hidden_by_maximize(app: &FilmcraftApp) -> bool {
    app.ui.keys.maximized.is_some_and(|p| p != PanelKind::Program && app.ui.dock.is_docked(p) && app.ui.dock.is_docked(PanelKind::Program))
}

/// Whether the pick armed for `command` at `document_epoch` can still sample the Program picture.
fn matte_pick_is_current(app: &FilmcraftApp, document_epoch: u64) -> bool {
    app.session.document_epoch == document_epoch
        && matte_picture_unavailable(app).is_none()
        && app.ui.dock.is_visible(PanelKind::Program)
        && !matte_program_hidden_by_maximize(app)
}

/// The command of the Color Matte pick that is armed.
fn armed_matte(app: &FilmcraftApp) -> Option<&str> {
    app.ui.matte_eyedropper.as_ref().map(|armed| armed.command.as_str())
}

/// Ends the armed pick of `command`; whether there was one.
fn clear_matte_pick(app: &mut FilmcraftApp, command: &str) -> bool {
    if armed_matte(app) != Some(command) {
        return false;
    }
    super::eyedropper::disarm(app);
    true
}

/// Handles this form's dismissals and sample outcomes, stops picking when the Program picture becomes unavailable,
/// and announces a handoff to another picker while leaving focus with that picker.
fn matte_pass(app: &mut FilmcraftApp, ctx: &egui::Context, form: &mut HostedParamDialog, command: &str, view: &Mutex<MatteView>) {
    use craft_ui::contract::{Politeness, announce};

    if let Some(sampled) = view.lock().ok().and_then(|mut v| v.sampled.take()) {
        announce(ctx, sampled, Politeness::Polite);
    }
    let mut focus = super::eyedropper::take_matte_dismissal(app, command);
    if form.take_sampling_ended() && clear_matte_pick(app, command) {
        focus = true;
    }
    if let Some(MatteEyedropper { command: armed, document_epoch, .. }) = &app.ui.matte_eyedropper
        && armed == command
        && !matte_pick_is_current(app, *document_epoch)
    {
        super::eyedropper::disarm(app);
        let hidden = !app.ui.dock.is_visible(PanelKind::Program) || matte_program_hidden_by_maximize(app);
        let reason = matte_picture_unavailable(app).or_else(|| hidden.then(|| tl!("Show the Program picture to sample a color.")));
        match reason {
            Some(reason) => announce(ctx, tlf!("Color picking stopped. {reason}", reason), Politeness::Polite),
            None => announce(ctx, tl!("Color picking stopped."), Politeness::Polite),
        }
        focus = true;
    }
    if app.ui.matte_outcome.as_ref().is_some_and(|outcome| outcome.command == command)
        && let Some(outcome) = app.ui.matte_outcome.take()
    {
        match outcome.color {
            Some(rgb) => {
                let [r, g, b, _] = super::eyedropper::eyedropper_value(rgb);
                form.set_field("color", FieldValue::Color([r, g, b]));
                let sampled = tlf!("Sampled color {color}", color = filmcraft_color::to_hex([r, g, b, 1.0]));
                if let Ok(mut view) = view.lock() {
                    view.sampled = Some(sampled);
                }
            }
            None => announce(ctx, tl!("Eyedropper: no picture to sample"), Politeness::Polite),
        }
        focus = true;
    }
    let armed = armed_matte(app) == Some(command);
    let picking = super::eyedropper::is_armed(app);
    if let Ok(mut view) = view.lock() {
        if view.armed && !armed && picking {
            announce(ctx, tl!("Color picking stopped."), Politeness::Polite);
        }
        view.focus = !picking && (view.focus || focus);
        view.armed = armed;
        view.unavailable = matte_picture_unavailable(app);
    }
}

/// Arms or ends this form's Eyedropper, revealing the Program picture a panel or a maximized frame hides.
fn toggle_matte_pick(app: &mut FilmcraftApp, command: &str) {
    if armed_matte(app) == Some(command) {
        super::eyedropper::dismiss(app);
        return;
    }
    if matte_picture_unavailable(app).is_some() {
        return;
    }
    if !app.ui.dock.is_visible(PanelKind::Program) {
        app.show_panel(PanelKind::Program);
    }
    if matte_program_hidden_by_maximize(app) {
        app.ui.keys.maximized = None;
    }
    let target = MatteEyedropper { command: command.to_owned(), document_epoch: app.session.document_epoch, center: false };
    super::eyedropper::arm_matte(app, target);
}

/// Runs the command; `Ok(Some(status))` keeps the dialog open with that status line (Find), `Ok(None)` closes it.
fn run(app: &mut FilmcraftApp, command: &str, mut p: Value) -> Result<Option<String>, String> {
    if command == "markers.addFlashCue" && p["name"].as_str().is_some_and(str::is_empty) {
        p.as_object_mut().map(|m| m.remove("name"));
    }
    if command == "sequence.transcribe" && p["language"] == "auto" {
        p.as_object_mut().map(|m| m.remove("language"));
    }
    // the app transcribes in the background: the Transcript tab and Progress show how far
    if command == "sequence.transcribe" {
        p["wait"] = json!(false);
    }
    // without the speech model, ask to download it first, then transcribe (G19)
    if command == "sequence.transcribe" && crate::panels::speech_model::request(app, command, p.clone()) {
        return Ok(None);
    }
    // the as-shot white balance takes no temperature / tint
    if command == "clip.sourceSettings"
        && p["whiteBalance"] == "asShot"
        && let Some(m) = p.as_object_mut()
    {
        m.remove("temperature");
        m.remove("tint");
    }
    let result = app.session.execute(command, p).map_err(|e| e.to_string())?;
    if command == "edit.find" {
        return Ok(Some(tlf!("Match {n} of {total}", n = result["index"].as_u64().unwrap_or(0) + 1, total = result["matches"].as_u64().unwrap_or(0))));
    }
    if command == "file.saveAsTemplate" {
        app.ui.status = tlf!("Saved template {path}", path = result["path"].as_str().unwrap_or_default());
    }
    // a job only when something needs the model: transcripts all from the media cache are stored already
    if command == "sequence.transcribe" && result["job"].is_u64() {
        app.ui.status = tl!("Transcribing in the background (see the Text panel or Progress)").into();
    }
    if command == "clip.sceneEditDetection" {
        app.ui.status = tl!("Scene Edit Detection: analysing in the background (see Progress)").into();
    }
    Ok(None)
}

impl FormOwner for MenuForm {
    fn each_pass(&mut self, app: &mut FilmcraftApp, ctx: &egui::Context, form: &mut HostedParamDialog) -> ActionDone {
        if is_matte_command(self.command) {
            if self.document_epoch != app.session.document_epoch {
                // another project replaced the one this form was opened in: it must not edit the replacement
                clear_matte_pick(app, self.command);
                let stopped = tl!("The project changed. Reopen the Color Matte form to continue.");
                app.ui.status = stopped.to_string();
                craft_ui::contract::announce(ctx, stopped, craft_ui::contract::Politeness::Polite);
                return ActionDone::Close;
            }
            matte_pass(app, ctx, form, self.command, &self.matte);
        }
        if self.command == "sequence.autoReframe" {
            reframe_name_pass(app, form, &mut self.carried);
        }
        ActionDone::Stay
    }

    fn action(&mut self, app: &mut FilmcraftApp, _: &mut HostedParamDialog, id: &str) -> ActionDone {
        match id {
            MATTE_EYEDROPPER => toggle_matte_pick(app, self.command),
            MATTE_CENTER => {
                if let Some(MatteEyedropper { command, center, .. }) = app.ui.matte_eyedropper.as_mut()
                    && command == self.command
                {
                    *center = true;
                }
            }
            _ => {}
        }
        ActionDone::Stay
    }

    fn closed(&mut self, app: &mut FilmcraftApp, _: bool) {
        if is_matte_command(self.command) {
            clear_matte_pick(app, self.command);
            if app.ui.matte_outcome.as_ref().is_some_and(|outcome| outcome.command == self.command) {
                app.ui.matte_outcome = None;
            }
        }
    }

    fn accept(&mut self, app: &mut FilmcraftApp, ctx: &egui::Context, result: &ParamResult) -> Accepted {
        if is_matte_command(self.command) && self.document_epoch != app.session.document_epoch {
            return Accepted::Close;
        }
        let fields = &result.fields;
        let mut p = serde_json::to_value(fields).unwrap_or_else(|_| json!({}));
        if self.command == "clip.editMetadata" {
            if self.carried["epoch"] != app.session.document_epoch || self.carried["revision"] != app.session.revision {
                return Accepted::Refused(tl!("The project changed. Reopen Edit Metadata to review the current values.").into());
            }
            let mut edits = json!({});
            for key in LOG_FIELDS {
                let value = fields.text(key).unwrap_or_default();
                if fields.bool(&format!("clear{key}")) == Some(true) {
                    edits[key] = json!("");
                } else if !value.is_empty() {
                    edits[key] = json!(value);
                }
            }
            if edits.as_object().is_none_or(|m| m.is_empty()) {
                return Accepted::Close;
            }
            p = json!({"fields":edits});
        }
        if self.command == "edit.find" {
            let timeline = fields.text("scope") == Some("timeline");
            p = if timeline {
                // The timeline scope shows only the text and where to look: the hidden project rows' column,
                // operator and case (kept from an earlier project Find) do not apply.
                json!({"scope": "timeline", "rows": [{"text": fields.text("row.0.text").unwrap_or_default()}], "in": fields.text("in").unwrap_or("all")})
            } else if fields.text("scope") == Some("markers") {
                // The Markers scope shows no operator or second row: the hidden project rows' do not apply.
                json!({
                    "scope": "markers",
                    "rows": [{"text": fields.text("row.0.text").unwrap_or_default()}],
                    "in": fields.text("markerIn").unwrap_or("all"),
                    "color": fields.text("markerColor").unwrap_or_default(),
                    "kind": fields.text("markerKind").unwrap_or_default(),
                    "caseSensitive": fields.bool("caseSensitive").unwrap_or(false),
                })
            } else {
                let mut rows: Vec<_> = (0..2)
                    .map(|n| {
                        json!({
                            "column": fields.text(&format!("row.{n}.column")).unwrap_or("Name"),
                            "operator": fields.text(&format!("row.{n}.operator")).unwrap_or("contains"),
                            "text": fields.text(&format!("row.{n}.text")).unwrap_or_default(),
                        })
                    })
                    .collect();
                // The form shows two criteria; a saved query's further ones go back unchanged.
                rows.extend(self.carried["rows"].as_array().into_iter().flatten().skip(2).cloned());
                json!({"scope": "project", "rows": rows, "matchAll": fields.text("match") != Some("any"), "caseSensitive": fields.bool("caseSensitive").unwrap_or(false), "in": fields.text("in").unwrap_or("all")})
            };
        }
        if let Some(color) = fields.color("color") {
            p["color"] = json!(filmcraft_color::to_hex([color[0], color[1], color[2], 1.0]));
        }
        for key in ["item", "items", "bin", "sequence"] {
            if let Some(v) = self.carried.get(key) {
                p[key] = v.clone();
            }
        }
        match run(app, self.command, p) {
            Ok(Some(status)) => {
                result.remember(ctx);
                Accepted::KeepOpen(status)
            }
            Ok(None) => {
                if self.command != "clip.editMetadata" {
                    result.remember(ctx);
                }
                Accepted::Close
            }
            Err(e) => Accepted::Refused(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_command_with_a_menu_dialog_can_be_bound() {
        crate::panels::clip_dialogs::tests::assert_dialog_commands_bindable("menu_dialogs::meta", |id| meta(id).is_some(), &["project.matteColor"]);
    }
}
