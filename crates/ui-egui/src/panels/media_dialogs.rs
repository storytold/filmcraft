//! Media management dialogs: Make Offline, Create Proxies and Project Manager (hosted forms) and the
//! entry to Link Media (`link_media.rs`). Their actions run engine commands (`media.*`,
//! `file.projectManager`).
//!
//! Automation ids:
//! - Link Media: `linkMedia.row.<n>`, `linkMedia.match.<fileName|extension|clipId|duration|mediaStart|metadata>`,
//!   `linkMedia.alignTimecode`, `linkMedia.relinkOthers`, `linkMedia.folder`, `linkMedia.folder.browse`,
//!   `linkMedia.exactName`, `linkMedia.search`, `linkMedia.candidate.<n>`, `linkMedia.preview`,
//!   `linkMedia.link`, `linkMedia.locate`, `linkMedia.offline`, `linkMedia.offlineAll`, `linkMedia.cancel`.
//! - Make Offline: `makeOffline.deleteFiles.keep`, `makeOffline.deleteFiles.delete`, `makeOffline.ok`, `makeOffline.cancel`.
//! - Create Proxies: `proxies.preset.<id>`, `proxies.destination`, `proxies.destination.browse`, `proxies.ok`, `proxies.cancel`.
//! - Project Manager: `pm.seq.<id>`, `pm.mode.<collect|consolidate>`, `pm.preset.<id>`, `pm.excludeUnused`,
//!   `pm.handles`, `pm.includeProxies`, `pm.includePreviews`, `pm.destination`, `pm.destination.browse`,
//!   `pm.calculate`, `pm.sizes`, `pm.ok`, `pm.cancel`.

use craft::host::{PickRequest, Picked};
use craft::ui::contract::Bind;
use craft::ui::patterns::form_dialogs::{DialogFields, HostedParamDialog, Param, ParamDialog, ParamKind, ParamResult};
use serde_json::{Value, json};

use crate::FilmcraftApp;

fn mb(b: u64) -> String {
    if b >= 1 << 30 { format!("{:.2} GB", b as f64 / (1u64 << 30) as f64) } else { format!("{:.1} MB", b as f64 / (1u64 << 20) as f64) }
}

/// Menu / shortcut entry points without params open a dialog. Returns None for other ids.
pub fn route(app: &mut FilmcraftApp, ctx: &egui::Context, id: &str, params: &Value) -> Option<Result<Value, String>> {
    let empty = params.as_object().is_none_or(|m| m.is_empty());
    if !empty {
        return None;
    }
    let enabled = |app: &FilmcraftApp, id: &str| filmcraft_engine::find_command(id).map_or(Ok(()), |c| (c.enabled)(&app.session));
    match id {
        "media.linkMedia" => {
            let r = app.session.execute("media.linkMedia", json!({})).map_err(|e| e.to_string());
            if let Ok(v) = &r
                && v["missing"].as_array().is_some_and(|a| a.is_empty())
            {
                app.ui.status = tl!("All media is online.").into();
                return Some(r);
            }
            super::link_media::open(app, ctx, Vec::new());
            Some(r)
        }
        "media.makeOffline" => Some(enabled(app, id).and_then(|_| {
            let count = app.session.state.project_selection.len();
            let form = HostedParamDialog::command(ctx, "makeOffline", DialogFields::new(), move |fields| {
                ParamDialog::command(
                    "makeOffline",
                    tl!("Make Offline"),
                    vec![
                        Param::read_only_text(
                            "count",
                            "",
                            tlf!("Make {n} selected clip(s) offline. Their clips show the offline slate until you link them again.", n = count),
                        )
                        .full_width(),
                        Param::new(
                            "deleteFiles",
                            "",
                            ParamKind::radio(
                                vec![("keep".into(), tl!("Media files remain on disk").into()), ("delete".into(), tl!("Media files are deleted").into())],
                                Some("keep".into()),
                            ),
                        ),
                    ],
                )
                .values(Bind::bound(fields))
            });
            super::command_forms::open(app, ctx, form, Box::new(MakeOfflineForm))
        })),
        "media.createProxies" => Some(enabled(app, id).and_then(|_| {
            let items: Vec<u64> = app.session.state.project_selection.iter().map(|i| i.0).collect();
            let count = items.len();
            let form = HostedParamDialog::command(ctx, "proxies", DialogFields::new(), move |fields| {
                let presets = filmcraft_engine::proxies::PRESETS.iter().filter(|p| p.proxy).map(|p| (p.id.to_string(), p.label.into())).collect();
                ParamDialog::command(
                    "proxies",
                    tl!("Create Proxies"),
                    vec![
                        Param::read_only_text("count", "", tlf!("{n} clip(s) selected.", n = count)).full_width(),
                        Param::section(tl!("Format and size")),
                        Param::new("preset", "", ParamKind::radio(presets, Some(filmcraft_engine::proxies::DEFAULT_PROXY_PRESET.into()))),
                        Param::section(tl!("Destination")),
                        // the Destination heading names the field, as production's: no caption beside it
                        Param::new("destination", tl!("Destination"), ParamKind::text(""))
                            .browse(craft::ui::runtime::requests::PathKind::Folder)
                            .hide_caption()
                            .hint(tl!("Next to the original media, in a Proxies folder")),
                        Param::read_only_text(
                            "note",
                            "",
                            tl!("Proxies are made in the background and attached when done. Export always uses full-resolution media."),
                        )
                        .full_width(),
                    ],
                )
                .values(Bind::bound(fields))
            });
            super::command_forms::open(app, ctx, form, Box::new(ProxiesForm { items }))
        })),
        "media.attachProxies" | "media.reconnectFullRes" => {
            let item = app.session.state.project_selection.first().copied();
            let Some(item) = item else { return Some(Err("select a clip in the Project panel".into())) };
            let command = id.to_string();
            let request = PickRequest::open("relink").filter(tl!("Media"), filmcraft_media::VIDEO_EXTENSIONS).by_reference();
            // The hint is set before `pick`: an answer that comes before it returns clears it, and a refusal clears it here.
            app.pending_relink = Some((command.clone(), json!({"item": item.0})));
            let result = app.pick(request, {
                let command = command.clone();
                move |app, picked| match picked {
                    Picked::Paths(paths) => {
                        app.pending_relink = None;
                        if let Some(path) = paths.first()
                            && let Err(e) = app.session.execute(&command, json!({"item": item.0, "path": path.to_string_lossy()}))
                        {
                            app.ui.status = e.to_string();
                        }
                    }
                    Picked::Handles(_) => {}
                    _ => app.pending_relink = None,
                }
            });
            if result.is_err() {
                app.pending_relink = None;
            }
            Some(result)
        }
        "file.projectManager" => Some(enabled(app, id).and_then(|_| {
            let sequences: Vec<(u64, String)> = app.session.project.sequences().map(|s| (s.id.0, s.name.clone())).collect();
            let active = app.session.state.active_sequence.map(|s| s.0);
            let dest = app
                .session
                .path
                .as_deref()
                .and_then(|p| std::path::Path::new(p).parent())
                .map(|d| d.join(tlf!("{name} (copy)", name = app.session.project.name)).to_string_lossy().into_owned())
                .unwrap_or_default();
            let ids: Vec<u64> = sequences.iter().map(|(id, _)| *id).collect();
            let form = HostedParamDialog::command(ctx, "pm", DialogFields::new(), move |fields| {
                let mut rows = vec![Param::section(tl!("Sequences"))];
                rows.extend(sequences.iter().map(|(id, name)| Param::new(format!("seq.{id}"), name.clone(), ParamKind::bool(Some(*id) == active))));
                let presets = filmcraft_engine::proxies::PRESETS.iter().filter(|p| !p.proxy).map(|p| (p.id.to_string(), p.label.into())).collect();
                rows.extend([
                    Param::section(tl!("Resulting Project")),
                    Param::new(
                        "mode",
                        "",
                        ParamKind::radio(
                            vec![
                                ("collect".into(), tl!("Collect Files and Copy to New Location").into()),
                                ("consolidate".into(), tl!("Consolidate and Transcode").into()),
                            ],
                            Some("collect".into()),
                        ),
                    ),
                    Param::new("preset", "", ParamKind::radio(presets, Some("prores_lt".into())))
                        .under_option("consolidate")
                        .visible_when("mode", "consolidate"),
                    Param::section(tl!("Options")),
                    Param::new("excludeUnused", tl!("Exclude Unused Clips"), ParamKind::bool(true)),
                    Param::new("handles", tl!("Include Handles"), ParamKind::int(Some(0), Some(600), 30))
                        .unit(craft::ui::runtime::env::UnitKind::Frames)
                        .enabled_when("mode", "consolidate"),
                    Param::new("includeProxies", tl!("Include Proxies"), ParamKind::bool(true)).enabled_when("mode", "collect"),
                    Param::new("includePreviews", tl!("Include Preview Files"), ParamKind::bool(false)),
                    Param::section(tl!("Destination Path")),
                    Param::new("destination", tl!("Destination"), ParamKind::text(dest.clone()))
                        .browse(craft::ui::runtime::requests::PathKind::Folder)
                        .hide_caption(),
                    Param::read_only_text("sizes", tl!("Disk space"), "—"),
                ]);
                let valid_destination = fields.text("destination").map_or(!dest.is_empty(), |s| !s.is_empty());
                let selected = sequences.iter().any(|(id, _)| fields.bool(&format!("seq.{id}")).unwrap_or(Some(*id) == active));
                ParamDialog::command("pm", tl!("Project Manager"), rows).values(Bind::bound(fields)).ok_enabled(valid_destination && selected).extra_buttons(
                    vec![(
                        "calculate".into(),
                        craft::ui::sections::FooterButton::new(tl!("Calculate"), craft::ui::sections::DialogRole::Other).stays_open(true),
                    )],
                )
            });
            super::command_forms::open(app, ctx, form, Box::new(ProjectManagerForm { sequences: ids }))
        })),
        _ => None,
    }
}

struct MakeOfflineForm;

impl super::command_forms::FormOwner for MakeOfflineForm {
    fn accept(&mut self, app: &mut FilmcraftApp, _: &egui::Context, result: &ParamResult) -> super::command_forms::Accepted {
        if let Err(error) = app.session.execute("media.makeOffline", json!({"deleteFiles": result.fields.text("deleteFiles") == Some("delete")})) {
            app.ui.status = error.to_string();
        }
        super::command_forms::Accepted::Close
    }
}

struct ProxiesForm {
    items: Vec<u64>,
}

impl super::command_forms::FormOwner for ProxiesForm {
    fn accept(&mut self, app: &mut FilmcraftApp, _: &egui::Context, result: &ParamResult) -> super::command_forms::Accepted {
        let fields = &result.fields;
        let destination = fields.text("destination").filter(|s| !s.is_empty());
        let params = json!({"items": self.items, "preset": fields.text("preset"), "destination": destination});
        match app.session.execute("media.createProxies", params) {
            Ok(value) => app.ui.status = tlf!("Creating {n} proxy file(s)…", n = value["outputs"].as_array().map_or(0, Vec::len)),
            Err(error) => app.ui.status = error.to_string(),
        }
        super::command_forms::Accepted::Close
    }
}

struct ProjectManagerForm {
    sequences: Vec<u64>,
}

fn pm_params(fields: &DialogFields, sequences: &[u64], dry: bool) -> Value {
    let selected: Vec<u64> = sequences.iter().copied().filter(|id| fields.bool(&format!("seq.{id}")).unwrap_or(false)).collect();
    json!({
        "destination": fields.text("destination").unwrap_or_default(),
        "mode": fields.text("mode").unwrap_or("collect"),
        "sequences": selected,
        "excludeUnused": fields.bool("excludeUnused").unwrap_or(true),
        "handles": fields.int("handles").unwrap_or(30),
        "preset": fields.text("preset").unwrap_or("prores_lt"),
        "includeProxies": fields.bool("includeProxies").unwrap_or(true),
        "includePreviews": fields.bool("includePreviews").unwrap_or(false),
        "dryRun": dry,
    })
}

impl super::command_forms::FormOwner for ProjectManagerForm {
    fn edited(&mut self, _: &mut FilmcraftApp, form: &mut HostedParamDialog, keys: &[String]) {
        if keys.iter().any(|k| k.starts_with("seq.") || ["mode", "excludeUnused", "handles", "preset"].contains(&k.as_str())) {
            form.set_param_text("sizes", "—");
        }
    }

    fn action(&mut self, app: &mut FilmcraftApp, form: &mut HostedParamDialog, id: &str) -> super::command_forms::ActionDone {
        if id == "calculate" {
            match app.session.execute("file.projectManager", pm_params(form.fields(), &self.sequences, true)) {
                Ok(v) => {
                    let original = mb(v["originalBytes"].as_u64().unwrap_or(0));
                    let result = mb(v["resultBytes"].as_u64().unwrap_or(0));
                    let n = v["files"].as_array().map_or(0, Vec::len);
                    form.set_param_text("sizes", tlf!("original {original} · resulting {result} ({n} files)", original, result, n));
                }
                Err(e) => form.refuse(Some(e.to_string().into())),
            }
        }
        super::command_forms::ActionDone::Stay
    }

    fn accept(&mut self, app: &mut FilmcraftApp, _: &egui::Context, result: &ParamResult) -> super::command_forms::Accepted {
        match app.session.execute("file.projectManager", pm_params(&result.fields, &self.sequences, false)) {
            Ok(v) => {
                app.ui.status = tlf!("Project Manager: writing {path}", path = v["project"].as_str().unwrap_or_default());
                super::command_forms::Accepted::Close
            }
            Err(e) => super::command_forms::Accepted::Refused(e.to_string()),
        }
    }
}
