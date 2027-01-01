//! Project Settings dialogs.

use craft::ui::buttons::Button;
use craft::ui::contract::{Bind, Props as _, Show as _};
use craft::ui::patterns::form_dialogs::{DialogFields, HostedParamDialog, Param, ParamDialog, ParamKind, ParamResult, ParamTab, SharedRows};
use craft::ui::runtime::{env::UnitKind, requests::PathKind};
use filmcraft_engine::proxies;
use filmcraft_time::TimeDisplay;
use serde_json::{Value, json};

use super::command_forms::{self, Accepted, FormOwner};
use crate::FilmcraftApp;

/// The scratch disks: the key and the translated label.
fn disks() -> [(&'static str, &'static str); 4] {
    [
        ("captured", tl!("Captured and Generated")),
        ("videoPreviews", tl!("Video Previews")),
        ("audioPreviews", tl!("Audio Previews")),
        ("autoSave", tl!("Project Auto Save")),
    ]
}

fn choice(key: &str, label: &str, options: Vec<(String, craft::ui::runtime::env::Label)>, value: &Value) -> Param {
    Param::new(key, label.to_owned(), ParamKind::choice(options, value.as_str().map(str::to_owned)))
}

fn pairs(values: &[(&str, &'static str)]) -> Vec<(String, craft::ui::runtime::env::Label)> {
    values.iter().map(|(id, label)| ((*id).to_owned(), (*label).into())).collect()
}

/// Open the Project Settings dialog the menu item `menu_id` names.
pub(crate) fn open(app: &mut FilmcraftApp, ctx: &egui::Context, menu_id: &str) -> Result<Value, String> {
    let settings = app.session.project.settings.clone();
    let mut general = app.session.execute("file.projectSettings.general", json!({})).map_err(|e| e.to_string())?;
    // Show the same choice as Sequence Settings, including after a sequence-only change.
    let document_epoch = app.session.document_epoch;
    let revision = app.session.revision;
    let sequence = app.session.state.active_sequence;
    let (original_display, formats) = match app.session.active_sequence() {
        Some(seq) => (seq.settings.display, TimeDisplay::VIDEO.as_slice()),
        None => (settings.video_display, TimeDisplay::ALL.as_slice()),
    };
    general["videoDisplay"] = json!(original_display.label());
    let scratch = filmcraft_engine::project_tools::scratch_paths(&app.session);
    let ingest = serde_json::to_value(&settings.ingest).unwrap_or_default();
    let mut fields = DialogFields::new();
    for key in ["renderer", "videoDisplay", "audioDisplay", "captureFormat"] {
        fields.set(key, general[key].as_str().unwrap_or_default());
    }
    for key in ["titleSafe", "actionSafe"] {
        for (i, axis) in ["horizontal", "vertical"].iter().enumerate() {
            fields.set(format!("{key}.{axis}"), general[key][i].as_f64().unwrap_or_default());
        }
    }
    for (key, value) in [
        ("captured", &settings.scratch.captured),
        ("videoPreviews", &settings.scratch.video_previews),
        ("audioPreviews", &settings.scratch.audio_previews),
        ("autoSave", &settings.scratch.auto_save),
    ] {
        fields.set(format!("scratch.{key}"), value.as_deref().unwrap_or_default());
    }
    fields.set("ingest.enabled", ingest["enabled"].as_bool().unwrap_or(false));
    fields.set("ingest.action", ingest["action"].as_str().unwrap_or_default());
    // The engine stores one preset for both actions. A saved proxy size must not become
    // the transcode size just because the user switches Action.
    let transcode = if ingest["action"] == "transcode" { settings.ingest.preset } else { String::new() };
    fields.set("ingest.transcodePreset", transcode.as_str());
    fields.set("ingest.destination", ingest["destination"].as_str().unwrap_or_default());

    let (title, key, ok): (&'static str, &'static str, &'static str) =
        super::menu_dialogs::meta("project.settings").ok_or_else(|| "missing Project Settings metadata".to_string())?;
    let project = app.session.project.name.clone();
    let original_ingest = ingest.clone();
    let tab = match menu_id {
        "file.projectSettings.scratchDisks" => 1,
        "project.ingestSettings" => 2,
        _ => 0,
    };
    let form = HostedParamDialog::new(ctx, key, fields, move |fields| {
        let mut general_rows = vec![
            Param::section(tl!("Video Rendering and Playback")),
            choice(
                "renderer",
                tl!("Renderer"),
                pairs(&[
                    (filmcraft_engine::project_tools::RENDERER_GPU, tl!("FilmCraft GPU Acceleration (wgpu)")),
                    (filmcraft_engine::project_tools::RENDERER_SOFTWARE, tl!("FilmCraft Software Only (CPU)")),
                ]),
                &general["renderer"],
            ),
            Param::section(tl!("Video")),
            choice(
                "videoDisplay",
                tl!("Display Format"),
                pairs(&formats.iter().map(|t| (t.label(), crate::i18n::t(t.label()))).collect::<Vec<_>>()),
                &general["videoDisplay"],
            ),
            Param::section(tl!("Audio")),
            choice(
                "audioDisplay",
                tl!("Display Format"),
                vec![("Audio Samples".into(), tl!("Audio Samples").into()), ("Milliseconds".into(), tl!("Milliseconds").into())],
                &general["audioDisplay"],
            ),
            Param::section(tl!("Capture")),
            choice("captureFormat", tl!("Capture Format"), pairs(&[("DV", tl!("DV")), ("HDV", tl!("HDV"))]), &general["captureFormat"]),
            Param::section(tl!("Action and Title Safe Areas")),
        ];
        for (name, label) in [("titleSafe", tl!("Title Safe Area")), ("actionSafe", tl!("Action Safe Area"))] {
            for (i, (axis, axis_label)) in [("horizontal", tl!("horizontal")), ("vertical", tl!("vertical"))].into_iter().enumerate() {
                let row = Param::new(
                    format!("{name}.{axis}"),
                    if i == 0 { label } else { "" },
                    ParamKind::number(Some(0.0), Some(50.0), general[name][i].as_f64().unwrap_or_default(), 1.0, 1),
                )
                .unit(UnitKind::Percent);
                general_rows.push(if i == 0 { row } else { row.beside_previous() });
                general_rows.push(Param::content_line(format!("{name}.{axis}.label"), axis_label).beside_previous());
            }
        }
        let mut scratch_rows = Vec::new();
        for (disk, label) in disks() {
            let field = format!("scratch.{disk}");
            // Production captioned each location on its own line over the field, Browse… and Same as Project; the
            // field keeps the caption as its accessible name.
            scratch_rows.push(Param::content_line(format!("{field}.caption"), tlf!("{label}:", label)));
            scratch_rows.push(Param::new(field.clone(), label, ParamKind::text("")).browse(PathKind::Folder).hint(tl!("Same as Project")).hide_caption());
            let companion = field.clone();
            let button_key = format!("{field}.same");
            let part = button_key.clone();
            scratch_rows.push(
                Param::custom(button_key, "", move |ui, values, context| {
                    let mut button = Button::new(tl!("Same as Project"));
                    if let Some(key) = context.part_key(&part) {
                        button = button.automation_key(key);
                    }
                    let out = button.show(ui);
                    if out.clicked() {
                        values.set(companion.clone(), "");
                    }
                    out.response
                })
                .beside_previous()
                .companions([field]),
            );
            let path = scratch[disk]["path"].as_str().unwrap_or_default();
            scratch_rows.push(Param::read_only_text(format!("scratch.{disk}.path"), "", tlf!("Path: {path}", path)).full_width());
        }
        let mut presets = vec![(String::new(), tl!("Default (ProRes 422 LT)").into())];
        // Keep a reduced-size preset explicitly saved by automation selectable on reopen.
        presets.extend(proxies::PRESETS.iter().filter(|p| !p.proxy || transcode == p.id).map(|p| (p.id.to_owned(), crate::i18n::t(p.label).into())));
        let ingest_rows = vec![
            Param::new("ingest.enabled", tl!("Ingest"), ParamKind::bool(ingest["enabled"].as_bool().unwrap_or(false))),
            choice(
                "ingest.action",
                tl!("Action"),
                vec![
                    ("copy".into(), tl!("Copy").into()),
                    ("transcode".into(), tl!("Transcode").into()),
                    ("createProxies".into(), tl!("Create Proxies").into()),
                    ("copyAndCreateProxies".into(), tl!("Copy and Create Proxies").into()),
                ],
                &ingest["action"],
            ),
            Param::new("ingest.transcodePreset", tl!("Transcode Preset"), ParamKind::choice(presets, Some(transcode.clone())))
                .visible_when("ingest.action", "transcode"),
            Param::content_line("ingest.progress", tl!("Follow transcodes in Window > Progress.")).visible_when("ingest.action", "transcode"),
            Param::new("ingest.destination", tl!("Destination"), ParamKind::text(ingest["destination"].as_str().unwrap_or_default()))
                .hint(tl!("Next to the media")),
        ];
        ParamDialog::new(key, title, vec![Param::read_only_text("project", tl!("Project"), project.clone())])
            .shared_rows(SharedRows::Above)
            .tabs(vec![
                ParamTab::new(tl!("General"), general_rows).key("general"),
                ParamTab::new(tl!("Scratch Disks"), scratch_rows).key("scratchDisks"),
                ParamTab::new(tl!("Ingest Settings"), ingest_rows).key("ingest"),
            ])
            .ok_label(ok.into())
            .values(Bind::bound(fields))
            .shaped(command_forms::width(command_forms::MENU_DIALOG))
    })
    .tab(tab);
    command_forms::open(app, ctx, form, Box::new(ProjectSettingsForm { ingest: original_ingest, original_display, document_epoch, revision, sequence }))
}

struct ProjectSettingsForm {
    ingest: Value,
    original_display: TimeDisplay,
    document_epoch: u64,
    /// The session's edit count when the dialog opened.
    revision: u64,
    sequence: Option<filmcraft_engine::project::ItemId>,
}

impl FormOwner for ProjectSettingsForm {
    fn accept(&mut self, app: &mut FilmcraftApp, _: &egui::Context, result: &ParamResult) -> Accepted {
        // Sequence IDs can repeat across projects. Refuse before writing any settings.
        if self.document_epoch != app.session.document_epoch {
            return Accepted::Refused(tl!("The project changed. Cancel and open Project Settings again.").into());
        }
        let fields = &result.fields;
        let text = |key| fields.text(key).unwrap_or_default();
        let display_changed = self.original_display.label() != text("videoDisplay");
        if display_changed && self.sequence != app.session.state.active_sequence {
            return Accepted::Refused(tl!("The active sequence changed. Cancel and open Project Settings again.").into());
        }
        // Undo restores the sequence ID counter, so a new sequence can reuse the ID of one that was undone. Any edit
        // or history step since the dialog opened may have done that: the shown display belongs to the old sequence.
        if display_changed && self.revision != app.session.revision {
            return Accepted::Refused(tl!("The project changed. Cancel and open Project Settings again.").into());
        }
        let path = |key| fields.text(key).filter(|s| !s.is_empty());
        let mut ingest = self.ingest.clone();
        ingest["enabled"] = json!(fields.bool("ingest.enabled").unwrap_or(false));
        ingest["action"] = json!(text("ingest.action"));
        if ingest["action"] == "transcode" {
            ingest["preset"] = json!(text("ingest.transcodePreset"));
        } else if self.ingest["action"] == "transcode" {
            // Leaving Transcode should restore the other action's default, not create full-size proxies.
            ingest["preset"] = json!("");
        }
        let destination = text("ingest.destination");
        if destination != self.ingest["destination"].as_str().unwrap_or_default() {
            ingest["destination"] = json!(path("ingest.destination"));
        }
        // A refused OK changes nothing: the typed paths are checked first (the scratch disks check every path before
        // they write one), a refused ingest puts the scratch disks back, and the general settings, all fixed choices
        // and bounded numbers, go last.
        let result = (|| -> Result<(), String> {
            let scratch = app.session.project.settings.scratch.clone();
            app.session
                .execute(
                    "file.projectSettings.scratchDisks",
                    json!({"captured": path("scratch.captured"), "videoPreviews": path("scratch.videoPreviews"),
                "audioPreviews": path("scratch.audioPreviews"), "autoSave": path("scratch.autoSave")}),
                )
                .map_err(|e| e.to_string())?;
            if ingest != self.ingest
                && let Err(e) = app.session.execute("project.ingestSettings", ingest)
            {
                if scratch != app.session.project.settings.scratch {
                    let back = json!({"captured": scratch.captured, "videoPreviews": scratch.video_previews,
                        "audioPreviews": scratch.audio_previews, "autoSave": scratch.auto_save});
                    if let Err(undo) = app.session.execute("file.projectSettings.scratchDisks", back) {
                        return Err(format!("{e} (the scratch disks stay changed: {undo})"));
                    }
                }
                return Err(e.to_string());
            }
            let mut general = json!({"renderer": text("renderer"),
                "audioDisplay": if text("audioDisplay") == "Milliseconds" { "milliseconds" } else { "samples" },
                "captureFormat": text("captureFormat"), "titleSafe": [fields.number("titleSafe.horizontal"), fields.number("titleSafe.vertical")],
                "actionSafe": [fields.number("actionSafe.horizontal"), fields.number("actionSafe.vertical")]});
            // Accepting unrelated settings must not copy a sequence override into the project.
            if display_changed {
                general["videoDisplay"] = json!(text("videoDisplay"));
            }
            app.session.execute("file.projectSettings.general", general).map_err(|e| e.to_string())?;
            Ok(())
        })();
        match result {
            Ok(()) => Accepted::Close,
            Err(e) => Accepted::Refused(e),
        }
    }
}
