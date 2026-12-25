//! Media management dialogs: Link Media (craft-browse's relink dialog, the engine running its actions), Make Offline,
//! Create Proxies and Project Manager (hosted forms). Their actions run engine commands (`media.*`,
//! `file.projectManager`).
//!
//! Automation ids:
//! - Link Media: `linkMedia.row.<n>`, `linkMedia.match.<fileName|extension|clipId|duration|mediaStart|metadata>`,
//!   `linkMedia.alignTimecode`, `linkMedia.relinkOthers`, `linkMedia.folder`, `linkMedia.browse`,
//!   `linkMedia.exactName`, `linkMedia.search`, `linkMedia.candidate.<n>`, `linkMedia.preview`,
//!   `linkMedia.link`, `linkMedia.locate`, `linkMedia.offline`, `linkMedia.offlineAll`, `linkMedia.cancel`.
//! - Make Offline: `makeOffline.deleteFiles.keep`, `makeOffline.deleteFiles.delete`, `makeOffline.ok`, `makeOffline.cancel`.
//! - Create Proxies: `proxies.preset.<id>`, `proxies.destination`, `proxies.destination.browse`, `proxies.ok`, `proxies.cancel`.
//! - Project Manager: `pm.seq.<id>`, `pm.mode.<collect|consolidate>`, `pm.preset.<id>`, `pm.excludeUnused`,
//!   `pm.handles`, `pm.includeProxies`, `pm.includePreviews`, `pm.destination`, `pm.destination.browse`,
//!   `pm.calculate`, `pm.sizes`, `pm.ok`, `pm.cancel`.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use craft::browse::thumbs::{DecodeRequest, DecodedThumb, FileThumbSource, ThumbDecoder, ThumbError};
use craft::browse::ui::relink::{
    Candidate, CandidateProblem, FileInfo, FolderEntry, Link, LinkFiles, LinkIdentity, RelinkCriterion, RelinkDialog, RelinkFlow, RelinkOptions, RelinkOutcome,
    RelinkRequest, RelinkRow, RelinkSearchLine, RelinkWords,
};
use craft::host::queue::Cancel;
use craft::host::{PickRequest, Picked};
use craft::theme::variant::Tone;
use craft::ui::contract::Bind;
use craft::ui::dialog::{DialogId, DialogResult, DialogStack, PromptChoice, StackDialog, StandardPrompt, dialog_id};
use craft::ui::patterns::form_dialogs::{DialogFields, HostedParamDialog, Param, ParamDialog, ParamKind, ParamResult};
use craft::ui::runtime::env::Label;
use serde_json::{Value, json};

use crate::FilmcraftApp;

fn mb(b: u64) -> String {
    if b >= 1 << 30 { format!("{:.2} GB", b as f64 / (1u64 << 30) as f64) } else { format!("{:.1} MB", b as f64 / (1u64 << 20) as f64) }
}

/// Moves rows whose proxy is no longer on the item from `attached` to `skipped`, so an Undo
/// after an earlier round is not reported as an attachment.
fn reconcile_attached_proxies(app: &FilmcraftApp, attached: Vec<Value>, skipped: &mut Vec<Value>, reason: &str, document: u64) -> Vec<Value> {
    let mut kept = Vec::new();
    for row in attached {
        let item = row["item"].as_u64();
        let path = row["path"].as_str();
        let still_attached = app.session.document_epoch == document
            && item
                .and_then(|id| app.session.project.item(filmcraft_project::ItemId(id)))
                .and_then(|it| it.as_media())
                .and_then(|m| m.proxy.as_ref())
                .is_some_and(|proxy| matches!(proxy, filmcraft_project::MediaRef::File { path: p } if Some(p.as_str()) == path));
        if still_attached {
            kept.push(row);
        } else {
            skipped.push(json!({"item": row["item"], "source": row["source"], "path": row["path"], "reason": reason}));
        }
    }
    kept
}

/// The clip's media path when the proxy batch starts, kept on attached rows so a reconciled row
/// still names its original source in the skipped results.
fn attach_sources(app: &FilmcraftApp) -> std::collections::HashMap<u64, String> {
    app.session
        .project
        .items
        .iter()
        .filter_map(|(id, item)| match item.as_media()?.media {
            filmcraft_project::MediaRef::File { ref path } => Some((id.0, path.clone())),
            _ => None,
        })
        .collect()
}

fn with_attach_sources(rows: Vec<Value>, sources: &std::collections::HashMap<u64, String>) -> Vec<Value> {
    rows.into_iter()
        .map(|mut row| {
            if row.get("source").is_none()
                && let Some(source) = row["item"].as_u64().and_then(|id| sources.get(&id))
            {
                row["source"] = json!(source);
            }
            row
        })
        .collect()
}

/// Run a partial proxy attachment, retrying only its deferred rows while keeping the attached,
/// skipped and unused results of earlier attempts for the final report.
fn attach_proxies_when_loaded(app: &mut FilmcraftApp, ctx: egui::Context, params: Value, total: usize, deadline: web_time::Instant) {
    let accumulated: Arc<Mutex<(Vec<Value>, Vec<Value>, Vec<Value>, Vec<Value>)>> = Arc::new(Mutex::new((Vec::new(), Vec::new(), Vec::new(), Vec::new())));
    let next_accumulated = Arc::clone(&accumulated);
    let document = app.session.document_epoch;
    let sources = attach_sources(app);
    let next_sources = sources.clone();
    let base = params.clone();
    let next = move |report: &Value| {
        let deferred = report["deferred"].as_array()?.clone();
        if deferred.is_empty() || web_time::Instant::now() >= deadline {
            return None;
        }
        let mut acc = next_accumulated.lock().unwrap_or_else(PoisonError::into_inner);
        acc.0.extend(with_attach_sources(report["attached"].as_array().cloned().unwrap_or_default(), &next_sources));
        acc.1.extend(report["skipped"].as_array().cloned().unwrap_or_default());
        acc.2.extend(report["unused"].as_array().cloned().unwrap_or_default());
        acc.3 = deferred.clone();
        let mut next = base.clone();
        next["items"] = json!(deferred.iter().filter_map(|d| d["item"].as_u64()).collect::<Vec<_>>());
        next["paths"] = json!(deferred.iter().filter_map(|d| d["path"].as_str()).collect::<Vec<_>>());
        Some(next)
    };
    app.execute_partial_in_document_when_loaded("media.attachProxies", params, next, move |app, r| {
        let (mut attached, mut skipped, mut unused, pending) = {
            let mut acc = accumulated.lock().unwrap_or_else(PoisonError::into_inner);
            std::mem::take(&mut *acc)
        };
        match r {
            Ok(report) => {
                attached.extend(with_attach_sources(report["attached"].as_array().cloned().unwrap_or_default(), &sources));
                skipped.extend(report["skipped"].as_array().cloned().unwrap_or_default());
                unused.extend(report["unused"].as_array().cloned().unwrap_or_default());
                skipped.extend(report["deferred"].as_array().cloned().unwrap_or_default());
                attached = reconcile_attached_proxies(app, attached, &mut skipped, "the proxy is no longer attached", document);
                let result = Ok(json!({"attached": attached, "skipped": skipped, "unused": unused}));
                super::info_dialogs::proxy_results(app, &ctx, total, result);
            }
            Err(e) => {
                attached = reconcile_attached_proxies(app, attached, &mut skipped, &e, document);
                for row in pending {
                    skipped.push(json!({"item": row["item"], "source": row["source"], "path": row["path"], "reason": e}));
                }
                if attached.is_empty() && skipped.is_empty() && unused.is_empty() {
                    super::info_dialogs::proxy_results(app, &ctx, total, Err(e));
                } else {
                    if pending_empty(&skipped, &e) {
                        skipped.push(json!({"source": "", "reason": e}));
                    }
                    let result = Ok(json!({"attached": attached, "skipped": skipped, "unused": unused}));
                    super::info_dialogs::proxy_results(app, &ctx, total, result);
                }
            }
        }
    });
}

/// Whether the error has no per-clip skipped row yet, so the generic error row is still needed.
fn pending_empty(skipped: &[Value], reason: &str) -> bool {
    !skipped.iter().any(|row| row["reason"].as_str() == Some(reason) && row.get("item").is_some())
}

/// The selected items that are file media, the ones a proxy can be attached to.
fn file_clips(app: &FilmcraftApp) -> Vec<u64> {
    let project = &app.session.project;
    let file = |id: &filmcraft_project::ItemId| {
        project.item(*id).and_then(|i| i.as_media()).is_some_and(|m| matches!(m.media, filmcraft_project::MediaRef::File { .. }))
    };
    app.session.state.project_selection.iter().filter(|id| file(id)).map(|id| id.0).collect()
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
            if !open_link_media(app, ctx, Vec::new())
                && let Ok(v) = &r
            {
                app.ui.status = nothing_to_link(v);
            }
            Some(r)
        }
        "media.makeOffline" => Some(enabled(app, id).and_then(|_| {
            // The clips the dialog counts are the ones it makes offline, whatever is selected when it is accepted.
            let items: Vec<u64> = app.session.state.project_selection.iter().map(|i| i.0).collect();
            let count = items.len();
            let form = HostedParamDialog::command(ctx, "makeOffline", DialogFields::new(), move |fields| {
                ParamDialog::command(
                    "makeOffline",
                    tl!("Make Offline"),
                    vec![
                        // The question is the dialog's content, in body text as production's, not a muted note.
                        Param::content_line(
                            "count",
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
                // Production's window stood 339 px wide.
                .shaped(super::command_forms::width(craft::ui::contract::LeastWidth::Points(323)))
            });
            super::command_forms::open(app, ctx, form, Box::new(MakeOfflineForm { items }))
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
                        Param::content_line("count", tlf!("{n} clip(s) selected.", n = count)).full_width(),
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
                // Production accented Create Proxies' OK.
                .accent_ok(true)
            });
            super::command_forms::open(app, ctx, form, Box::new(ProxiesForm { items }))
        })),
        // Several clips: one pick of several files, each attached to the clip it is named for (#2280). Only file
        // clips take a proxy, so a selection that also holds sequences or bins asks for the clips' files.
        "media.attachProxies" if file_clips(app).len() > 1 => {
            let items = file_clips(app);
            // the clip ids name clips of this document only: another project opened meanwhile drops the pick
            let epoch = app.session.document_epoch;
            let ctx = ctx.clone();
            let request = PickRequest::open_many("proxies").title(tl!("Attach Proxies")).filter(tl!("Media"), filmcraft_media::VIDEO_EXTENSIONS);
            // By reference, so a browser hands over handles instead of reading every video into memory.
            let browser = || tl!("In the browser, attach a proxy to one clip at a time").to_string();
            Some(app.pick_by_reference(
                request,
                move |app, picked| match picked {
                    Picked::Paths(_) if app.session.document_epoch != epoch => app.ui.status = tl!("Nothing attached: another project opened meanwhile").into(),
                    Picked::Paths(paths) => {
                        let paths: Vec<String> = paths.iter().map(|p| p.to_string_lossy().into_owned()).collect();
                        // a proxy header still being fetched (the browser) is retried once it is there
                        let total = items.len();
                        let params = json!({"items": items, "paths": paths, "byName": true, "partial": true});
                        let results_ctx = ctx.clone();
                        attach_proxies_when_loaded(
                            app,
                            results_ctx,
                            params,
                            total,
                            web_time::Instant::now() + crate::app::loading_retry::LOADING_RETRY_TIMEOUT,
                        );
                    }
                    // a failure's own message is already in the status bar (`finish_pick`)
                    Picked::Cancelled | Picked::Failed(_) | Picked::Unavailable(_) => {}
                    _ => app.ui.status = browser(),
                },
                move |app, _| app.ui.status = browser(),
            ))
        }
        "media.attachProxies" | "media.reconnectFullRes" => {
            let item = app.session.state.project_selection.first().copied();
            let Some(item) = item else { return Some(Err("select a clip in the Project panel".into())) };
            let command = id.to_string();
            let epoch = app.session.document_epoch;
            let request = PickRequest::open("relink").filter(tl!("Media"), filmcraft_media::VIDEO_EXTENSIONS).by_reference();
            // The hint is set before `pick`: an answer that comes before it returns clears it, and a refusal (a pick is
            // already open) puts back the hint of the pick that is open.
            let previous = app.pending_relink.replace((command.clone(), json!({"item": item.0})));
            let result = app.pick_by_reference(
                request,
                {
                    let command = command.clone();
                    move |app, picked| match picked {
                        Picked::Paths(_) if app.session.document_epoch != epoch => {
                            app.pending_relink = None;
                            app.ui.status = tl!("Nothing attached: another project opened meanwhile").into();
                        }
                        Picked::Paths(paths) => {
                            app.pending_relink = None;
                            if let Some(path) = paths.first() {
                                // a proxy header still being fetched (the browser) is retried once it is there
                                app.execute_in_document_when_loaded(&command, json!({"item": item.0, "path": path.to_string_lossy()}), |app, r| {
                                    if let Err(e) = r {
                                        app.ui.status = e;
                                    } else {
                                        crate::clear_replaced_request_status(app);
                                    }
                                });
                            }
                        }
                        _ => app.pending_relink = None,
                    }
                },
                |app, handles| app.relink_handles(handles),
            );
            if result.is_err() {
                app.pending_relink = previous;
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
                    Param::separator("resultRule"),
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
                    Param::separator("optionsRule"),
                    Param::section(tl!("Options")),
                    Param::new("excludeUnused", tl!("Exclude Unused Clips"), ParamKind::bool(true)),
                    Param::new("handles", tl!("Include Handles"), ParamKind::int(Some(0), Some(600), 30))
                        .unit(craft::ui::runtime::env::UnitKind::Frames)
                        // Production wrote the unit out: "30 frames".
                        .unit_label(tl!("frames"))
                        .enabled_when("mode", "consolidate"),
                    Param::new("includeProxies", tl!("Include Proxies"), ParamKind::bool(true)).enabled_when("mode", "collect"),
                    Param::new("includePreviews", tl!("Include Preview Files"), ParamKind::bool(false)),
                    Param::separator("destinationRule"),
                    Param::section(tl!("Destination Path")),
                    Param::new("destination", tl!("Destination"), ParamKind::text(dest.clone()))
                        .browse(craft::ui::runtime::requests::PathKind::Folder)
                        .hide_caption(),
                    // Production's "Disk space: —" stood at the row start, its caption part of the line: the row's
                    // caption names it and the line carries the words.
                    Param::read_only_text("sizes", tl!("Disk space"), tl!("Disk space: —")).hide_caption().action("calculate", tl!("Calculate")),
                ]);
                let valid_destination = fields.text("destination").map_or(!dest.is_empty(), |s| !s.is_empty());
                let selected = sequences.iter().any(|(id, _)| fields.bool(&format!("seq.{id}")).unwrap_or(Some(*id) == active));
                ParamDialog::command("pm", tl!("Project Manager"), rows)
                    .values(Bind::bound(fields))
                    .ok_enabled(valid_destination && selected)
                    // Production accented Project Manager's OK.
                    .accent_ok(true)
            });
            super::command_forms::open(app, ctx, form, Box::new(ProjectManagerForm { sequences: ids }))
        })),
        _ => None,
    }
}

struct MakeOfflineForm {
    /// The selection the dialog opened for.
    items: Vec<u64>,
}

impl super::command_forms::FormOwner for MakeOfflineForm {
    fn accept(&mut self, app: &mut FilmcraftApp, _: &egui::Context, result: &ParamResult) -> super::command_forms::Accepted {
        let params = json!({"items": self.items, "deleteFiles": result.fields.text("deleteFiles") == Some("delete")});
        if let Err(error) = app.session.execute("media.makeOffline", params) {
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
        if keys
            .iter()
            .any(|k| k.starts_with("seq.") || ["mode", "excludeUnused", "handles", "preset", "includeProxies", "includePreviews"].contains(&k.as_str()))
        {
            form.set_param_text("sizes", tl!("Disk space: —"));
        }
    }

    fn action(&mut self, app: &mut FilmcraftApp, form: &mut HostedParamDialog, id: &str) -> super::command_forms::ActionDone {
        if id == "calculate" {
            match app.session.execute("file.projectManager", pm_params(form.fields(), &self.sequences, true)) {
                Ok(v) => {
                    let original = mb(v["originalBytes"].as_u64().unwrap_or(0));
                    let result = mb(v["resultBytes"].as_u64().unwrap_or(0));
                    let n = v["files"].as_array().map_or(0, Vec::len);
                    form.set_param_text("sizes", tlf!("Disk space: original {original} · resulting {result} ({n} files)", original, result, n));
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

// --- Link Media ---
//
// craft-browse's relink dialog with the engine running each action (`RelinkFlow::Host`): `poll` gives it the missing
// media each pass and runs the action it files (Search, Locate…, Link, Offline, Offline All) as an engine command, so
// the engine is only ever called from here. The Script-marks question (a relink the engine wants reviewed) is a child
// prompt of the dialog.

const LINK_KEY: &str = "linkMedia";
/// Rows the missing-media table and the candidate list show before they scroll.
const LINK_ROWS: u16 = 6;

/// The relink a Locate pick answers: the params with the item, and the path picked. The pick's continuation fills it;
/// [`poll_link_media`] takes it.
type Located = Arc<Mutex<Option<(Value, String)>>>;

static NEXT_LINK_MEDIA: AtomicU64 = AtomicU64::new(1);
static NEXT_SCRIPT_MARKS: AtomicU64 = AtomicU64::new(1);

/// The dialog instance a relink belongs to, and whether it is still alive.
#[derive(Clone)]
struct LinkOwner {
    instance: u64,
    epoch: u64,
    generation: u64,
    alive: Arc<AtomicBool>,
}

/// FilmCraft's Link Media: the relink dialog, the items left offline in it, and the Locate and review in flight.
pub(crate) struct LinkMedia {
    dialog: RelinkDialog<u64>,
    instance: u64,
    epoch: u64,
    /// The search the dialog last started; a relink completion from an older search must not
    /// replace its candidates or message.
    generation: u64,
    alive: Arc<AtomicBool>,
    /// Items the user left offline in this dialog; their rows are not listed.
    skipped: Vec<u64>,
    located: Located,
    /// The open Script-marks questions, one per source that needs review.
    review: Vec<DialogId>,
    /// The row count the dialog's message was last written for.
    counted: usize,
}

/// The dialog never reads a file: the engine checks the candidates it is given.
struct EngineReads;

impl LinkFiles for EngineReads {
    fn stat(&self, _: &std::path::Path) -> Option<FileInfo> {
        None
    }

    fn identity(&self, _: &std::path::Path) -> std::io::Result<LinkIdentity> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    fn list(&self, _: &std::path::Path) -> std::io::Result<Vec<FolderEntry>> {
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

/// The candidate preview: the frame one third into the file, at the size asked.
struct FramePreview {
    media: Arc<filmcraft_engine::MediaPool>,
    services: Arc<dyn filmcraft_engine::Services>,
}

impl ThumbDecoder for FramePreview {
    fn decode(&self, request: &DecodeRequest, cancel: &Cancel) -> Result<DecodedThumb, ThumbError> {
        let path = request.key.path.to_string_lossy();
        // A candidate whose picture FilmCraft can't show says why, as linking to it does.
        let source =
            self.media.open_file(&path, &*self.services).and_then(filmcraft_engine::dolby_vision::showable).map_err(|e| ThumbError::Failed(e.to_string()))?;
        if cancel.is_cancelled() {
            return Err(ThumbError::Cancelled);
        }
        let info = source.info();
        let side = info.video.as_ref().map_or(0, |v| v.width.max(v.height)).max(1) as f32;
        let scale = (request.side as f32 / side).min(1.0);
        let time = filmcraft_time::Tick(info.duration.0 / 3);
        let frame = source.video_frame(filmcraft_media::FrameRequest { time, scale }).map_err(|e| ThumbError::Failed(e.to_string()))?;
        Ok(DecodedThumb { width: frame.width, height: frame.height, rgba: frame.to_rgba8() })
    }
}

/// FilmCraft's words for the dialog: its message counts the clips left.
fn link_words(rows: usize) -> RelinkWords {
    let mut words = RelinkWords::default();
    words.message = Label::from(tlf!("{n} clip(s) can't find their media. Locate them, search a folder, or leave them offline.", n = rows));
    words.match_heading = Label::from(tl!("Match file properties:"));
    words.no_candidates = Label::from(tl!("No candidates yet — Search a folder or Locate the file."));
    words.offline = Label::from(tl!("Offline"));
    words.offline_all = Label::from(tl!("Offline All"));
    words
}

impl LinkMedia {
    fn new(rows: Vec<RelinkRow<u64>>, skipped: Vec<u64>, app: &FilmcraftApp) -> Self {
        let options = RelinkOptions::default()
            .flow(RelinkFlow::Host)
            .app_criterion(RelinkCriterion::new("fileName", tl!("File Name"), true))
            .app_criterion(RelinkCriterion::new("extension", tl!("File Extension"), true))
            .app_criterion(RelinkCriterion::new("clipId", tl!("Clip ID (fingerprint)"), true))
            .app_criterion(RelinkCriterion::new("duration", tl!("Duration"), true))
            .app_criterion(RelinkCriterion::new("mediaStart", tl!("Media Start"), false))
            .app_criterion(RelinkCriterion::new("metadata", tl!("Frame Size / Rate"), true))
            .app_option(RelinkCriterion::new("alignTimecode", tl!("Align Timecode"), false))
            .relink_others(true)
            .exact_names(true)
            .search_line(RelinkSearchLine::Single)
            .rows_shown(LINK_ROWS)
            // Production's preview box was 192 by 108 points.
            .preview_size(192, 108);
        let preview = FileThumbSource::new(Arc::new(FramePreview { media: Arc::clone(&app.session.media), services: Arc::clone(&app.session.services) }), None);
        let counted = rows.len();
        let dialog = RelinkDialog::new(rows, Arc::new(EngineReads), options).automation_key(LINK_KEY).words(link_words(counted)).preview(preview);
        let instance = NEXT_LINK_MEDIA.fetch_add(1, Ordering::Relaxed);
        let epoch = app.session.document_epoch;
        LinkMedia {
            dialog,
            instance,
            epoch,
            generation: 0,
            alive: Arc::new(AtomicBool::new(true)),
            skipped,
            located: Located::default(),
            review: Vec::new(),
            counted,
        }
    }

    fn owner(&self) -> LinkOwner {
        LinkOwner { instance: self.instance, epoch: self.epoch, generation: self.generation, alive: Arc::clone(&self.alive) }
    }

    /// The match properties and options the search and the relink take.
    fn params(&self) -> Value {
        let options = self.dialog.options();
        let on = |id: &str| options.app_criteria.iter().chain(&options.app_options).any(|c| c.id == id && c.on);
        json!({
            "match": {
                "fileName": on("fileName"), "extension": on("extension"), "clipId": on("clipId"),
                "duration": on("duration"), "mediaStart": on("mediaStart"), "metadata": on("metadata"),
            },
            "alignTimecode": on("alignTimecode"),
            "relinkOthers": options.relink_others,
        })
    }

    fn apply(&mut self, update: Update) {
        if update.clear {
            self.dialog.set_candidates(Vec::new(), None);
        }
        if let Some((candidates, selected)) = update.found {
            self.dialog.set_candidates(candidates, selected);
        }
        if let Some(message) = update.message {
            self.dialog.set_message(message);
        }
        if let Some(item) = update.skip {
            self.skipped.push(item);
        }
    }
}

impl StackDialog for LinkMedia {
    type Result = RelinkOutcome<u64>;

    fn id(&self) -> DialogId {
        self.dialog.id()
    }

    fn show(&mut self, ui: &mut egui::Ui, stack: &DialogStack) -> Option<DialogResult<RelinkOutcome<u64>>> {
        self.dialog.show(ui, stack)
    }

    fn key(&self) -> Option<&str> {
        Some(LINK_KEY)
    }

    fn json_fields(&self) -> Option<Value> {
        let d = &self.dialog;
        let rows: Vec<Value> = d
            .rows()
            .iter()
            .map(|r| {
                let file_name = r.link.stored.rsplit(['/', '\\']).next().unwrap_or(&r.link.stored);
                json!({"item": r.link.key, "name": r.owner, "fileName": file_name, "path": r.link.stored, "status": r.status})
            })
            .collect();
        let candidates: Vec<Value> = d
            .candidates()
            .iter()
            .map(|c| json!({"path": c.path.to_string_lossy(), "ok": c.ok, "identityMatch": c.same_file, "problems": problems_text(c)}))
            .collect();
        let options = d.options();
        let mut fields = json!({
            "rows": rows,
            "row": d.selected_row(),
            "candidates": candidates,
            "candidate": d.selected_candidate(),
            "folder": d.folder(),
            "exactName": options.exact_names,
            "relinkOthers": options.relink_others,
            "message": d.message(),
        });
        for check in options.app_criteria.iter().chain(&options.app_options) {
            fields[check.id] = json!(check.on);
        }
        Some(fields)
    }

    fn set_json_field(&mut self, _: &egui::Context, field: &str, value: Value) -> Result<(), String> {
        let flag = |value: &Value| value.as_bool().ok_or_else(|| format!("`{field}` takes true or false"));
        let d = &mut self.dialog;
        match field {
            "folder" => d.set_folder(value.as_str().ok_or("`folder` takes a path")?),
            "row" => {
                let at = value.as_u64().ok_or("`row` takes a row number")? as usize;
                if !d.select_row(at) {
                    return Err(format!("no row {at}"));
                }
            }
            "candidate" => {
                let at = match value.as_u64() {
                    Some(at) => Some(at as usize),
                    None if value.is_null() => None,
                    None => return Err("`candidate` takes a candidate number or null".into()),
                };
                if !d.select_candidate(at) {
                    return Err(format!("no candidate {}", at.unwrap_or_default()));
                }
            }
            other => {
                let on = flag(&value)?;
                if !d.set_check(other, on) {
                    return Err(format!("the Link Media dialog has no field `{other}`"));
                }
            }
        }
        Ok(())
    }

    fn cancelled(&mut self, ctx: &egui::Context) {
        self.alive.store(false, Ordering::SeqCst);
        self.dialog.cancelled(ctx);
        *self.located.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
}

impl Drop for LinkMedia {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::SeqCst);
    }
}

/// A candidate's problems in the user's words, as the engine wrote them.
fn problems_text(candidate: &Candidate) -> String {
    candidate
        .problems
        .iter()
        .filter_map(|p| match p {
            CandidateProblem::Other(text) => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// What an action leaves in the dialog.
#[derive(Default)]
struct Update {
    /// Forget the candidates.
    clear: bool,
    /// The search result, with the candidate to select.
    found: Option<(Vec<Candidate>, Option<usize>)>,
    message: Option<String>,
    skip: Option<u64>,
    /// A relink the engine wants reviewed: its params.
    review: Option<Value>,
    /// The Script-marks question that was answered.
    answered: Option<DialogId>,
}

/// The missing items that are listed: all but the ones left offline in the dialog.
fn missing_rows(app: &FilmcraftApp, skipped: &[u64]) -> Vec<RelinkRow<u64>> {
    app.session
        .offline
        .missing
        .iter()
        .filter(|id| !skipped.contains(&id.0))
        .filter_map(|id| {
            let item = app.session.project.item(*id)?;
            let media = item.as_media()?;
            let filmcraft_project::MediaRef::File { path } = &media.media else { return None };
            let file_name = path.rsplit(['/', '\\']).next().unwrap_or(path).to_string();
            let link = Link { key: id.0, name: file_name, stored: path.clone(), identity: None, page: None, embedded: false };
            let status = if media.offline { tl!("Offline") } else { tl!("Missing") };
            Some(RelinkRow::new(link, item.name.clone(), status).status_tone(Tone::Bad))
        })
        .collect()
}

/// Opens Link Media on the window's host when it has rows to list; one at a time. `skipped` are the missing items that
/// are offline already and not listed. Returns whether it had rows: with none there is nothing to link, and a dialog
/// opened empty would only close itself on the next pass.
pub(crate) fn open_link_media(app: &mut FilmcraftApp, ctx: &egui::Context, skipped: Vec<u64>) -> bool {
    let rows = missing_rows(app, &skipped);
    if rows.is_empty() {
        return false;
    }
    let dialog = LinkMedia::new(rows, skipped, app);
    // An open dialog stays as it is.
    let _ = super::dialogs::host(ctx).with(|h| h.open_unless_open_in(ctx, dialog).ok());
    true
}

/// The status when File ▸ Link Media… has nothing to link, from `media.linkMedia`'s result. The dialog lists every
/// entry of that result but those whose only problem is the clip's proxy, so with no row to list, every entry is a
/// proxy: missing (`proxyMissing`) or out of date (`proxyStale`, made from another file than the clip uses now). A proxy
/// is not linked in this dialog, so the message names the commands that fix it: a missing one is attached or made
/// again, an out-of-date one made again from the file the clip uses now.
fn nothing_to_link(result: &Value) -> String {
    let count = |status: &str| result["missing"].as_array().map_or(0, |all| all.iter().filter(|m| m["status"] == status).count());
    match (count("proxyMissing"), count("proxyStale")) {
        (0, 0) => tl!("All media is online.").into(),
        (n, 0) => tlf!(
            "All media is online. {n} proxy file(s) are missing: attach them with Clip > Proxy > Attach Proxies… or make them again with Clip > Proxy > Create Proxies…",
            n
        ),
        (0, n) => tlf!("All media is online. {n} proxy file(s) are out of date: make them again with Clip > Proxy > Create Proxies…", n),
        (missing, stale) => tlf!(
            "All media is online. {missing} proxy file(s) are missing and {stale} out of date: attach the missing ones with Clip > Proxy > Attach Proxies…, or make any of them again with Clip > Proxy > Create Proxies…",
            missing,
            stale
        ),
    }
}

/// Every frame: open Link Media when a project asks for it, keep its rows current, close it when none is left, and
/// run the action it filed.
pub(crate) fn poll_link_media(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let host = super::dialogs::host(ctx);
    if host.with(|h| h.take::<LinkMedia>()).is_some() {
        app.session.offline.prompt = false;
        return;
    }
    let Some(skipped) = host.with(|h| h.get::<LinkMedia>().map(|d| d.skipped.clone())) else {
        if app.session.offline.prompt {
            // Asked on open: list only the newly missing files, not the ones already offline.
            let s = &app.session;
            let skipped: Vec<u64> =
                s.offline.missing.iter().filter(|i| s.project.item(**i).and_then(|it| it.as_media()).is_some_and(|m| m.offline)).map(|i| i.0).collect();
            if !open_link_media(app, ctx, skipped) {
                app.session.offline.prompt = false;
            }
        }
        return;
    };
    let rows = missing_rows(app, &skipped);
    if rows.is_empty() {
        host.with(|h| h.close_by_id(dialog_id(LINK_KEY)));
        app.session.offline.prompt = false;
        return;
    }
    let work = host.with(|h| {
        let link = h.get_mut::<LinkMedia>()?;
        if link.counted != rows.len() {
            link.counted = rows.len();
            link.dialog.set_words(link_words(rows.len()));
        }
        link.dialog.set_rows(rows);
        let located = link.located.lock().unwrap_or_else(PoisonError::into_inner).take();
        Some((link.dialog.take_request(), located, link.params(), Arc::clone(&link.located), link.review.clone(), link.owner()))
    });
    let Some((request, located, params, slot, reviews, owner)) = work else { return };
    let mut updates = Vec::new();
    for id in reviews {
        if let Some(answer) = host.with(|h| h.take_by_id::<StandardPrompt>(id)) {
            updates.push((owner.clone(), answered_review(app, ctx, answer, id, &owner)));
        }
    }
    if let Some((params, path)) = located {
        relink_to(app, ctx, params, path, owner.clone());
    }
    if let Some(request) = request {
        if request == RelinkRequest::OfflineAll {
            if let Err(error) = app.session.execute("media.offlineAll", json!({})) {
                app.ui.status = error.to_string();
            }
            host.with(|h| h.close_by_id(dialog_id(LINK_KEY)));
            app.session.offline.prompt = false;
            return;
        }
        let request_owner = if matches!(request, RelinkRequest::Search { .. }) {
            host.with(|h| {
                let link = h.get_mut::<LinkMedia>()?;
                link.generation = link.generation.wrapping_add(1);
                Some(link.owner())
            })
            .unwrap_or_else(|| owner.clone())
        } else {
            owner.clone()
        };
        updates.push((request_owner.clone(), run_link_request(app, ctx, request, params, slot, request_owner)));
    }
    for (owner, update) in updates {
        finish(&host, &owner, update);
    }
}

/// Writes `update` into the originating dialog instance and opens the Script-marks question when
/// it asks one. A completion for a closed or replaced dialog changes no dialog state; one from
/// before a newer search keeps the newer search's candidates and message while still applying
/// the edit's status, skipped rows and review prompt.
fn finish(host: &craft::ui::shell::WindowDialogs, owner: &LinkOwner, mut update: Update) {
    let review = update.review.take();
    host.with(|h| {
        let Some(link) = h.get_mut::<LinkMedia>() else { return };
        if link.instance != owner.instance {
            return;
        }
        if let Some(answered) = update.answered.take() {
            link.review.retain(|open| *open != answered);
        }
        if link.generation != owner.generation {
            update.clear = false;
            update.found = None;
            update.message = None;
        }
        link.apply(update);
        if let Some(params) = review {
            let prompt_instance = NEXT_SCRIPT_MARKS.fetch_add(1, Ordering::Relaxed);
            let id = h.open_child(script_marks_prompt(params, prompt_instance), dialog_id(LINK_KEY));
            if let Some(link) = h.get_mut::<LinkMedia>() {
                link.review.push(id);
            }
        }
    });
}

fn run_link_request(app: &mut FilmcraftApp, ctx: &egui::Context, request: RelinkRequest<u64>, mut params: Value, slot: Located, owner: LinkOwner) -> Update {
    match request {
        RelinkRequest::Search { key, folder, exact_names, .. } => {
            params["folder"] = json!(folder);
            params["item"] = json!(key);
            params["exactName"] = json!(exact_names);
            search(app, params)
        }
        RelinkRequest::Locate { key, .. } => {
            params["item"] = json!(key);
            bind_relink_others(app, &mut params);
            locate(app, params, slot, &owner);
            Update::default()
        }
        RelinkRequest::Link { key, path, .. } => {
            params["item"] = json!(key);
            relink_to(app, ctx, params, path.to_string_lossy().into_owned(), owner);
            Update::default()
        }
        RelinkRequest::Offline { key, .. } => match app.session.execute("media.makeOffline", json!({"items": [key]})) {
            Ok(_) => Update { clear: true, skip: Some(key), ..Update::default() },
            Err(e) => Update { message: Some(e.to_string()), ..Update::default() },
        },
        // `poll_link_media` runs Offline All and closes the dialog.
        _ => Update::default(),
    }
}

fn search(app: &mut FilmcraftApp, params: Value) -> Update {
    let item = params.get("item").and_then(Value::as_u64);
    match app.session.execute("media.search", params) {
        Ok(v) => {
            let mut candidates: Vec<Candidate> = v["results"][0]["candidates"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .map(|c| {
                            let problems: Vec<String> =
                                c["problems"].as_array().map(|p| p.iter().filter_map(Value::as_str).map(str::to_owned).collect()).unwrap_or_default();
                            Candidate {
                                path: PathBuf::from(c["path"].as_str().unwrap_or_default()),
                                ok: c["ok"] == json!(true),
                                same_file: c["identityMatch"].as_bool(),
                                problems: if problems.is_empty() { Vec::new() } else { vec![CandidateProblem::Other(problems.join("; "))] },
                                identity: None,
                                score: 0,
                            }
                        })
                        .collect()
                })
                .unwrap_or_default();
            let pending: Vec<String> = v["pending"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|p| item.is_none() || p["item"].as_u64() == item)
                .filter_map(|p| p["path"].as_str().map(str::to_owned))
                .collect();
            for path in &pending {
                candidates.push(Candidate {
                    path: PathBuf::from(path),
                    ok: false,
                    same_file: None,
                    problems: vec![CandidateProblem::Other(tl!("Still loading; search the folder again to check it.").to_string())],
                    identity: None,
                    score: 0,
                });
            }
            let selected = candidates.iter().position(|c| c.ok);
            let message = if candidates.is_empty() {
                tl!("Nothing found with that name.").into()
            } else if !pending.is_empty() {
                tlf!("{n} matching file(s) are still loading. Search the folder again to check them.", n = pending.len())
            } else {
                String::new()
            };
            Update { found: Some((candidates, selected)), message: Some(message), ..Update::default() }
        }
        Err(e) => Update { message: Some(e.to_string()), ..Update::default() },
    }
}

/// Binds a relink's `Relink Others` option to the missing clips it saw when the action began, so a
/// retried read cannot expand its edit scope to clips that went missing while it waited.
fn bind_relink_others(app: &FilmcraftApp, params: &mut Value) {
    if params.get("relinkOthers").and_then(Value::as_bool) != Some(true) || params.get("othersItems").is_some() {
        return;
    }
    let skip = params.get("item").and_then(Value::as_u64);
    let items: Vec<u64> = app.session.offline.missing.iter().map(|id| id.0).filter(|id| Some(*id) != skip).collect();
    params["othersItems"] = json!(items);
}

/// Asks for the file of `params["item"]`: the answer reaches the dialog's `located` slot and `poll_link_media` relinks it.
fn locate(app: &mut FilmcraftApp, mut params: Value, located: Located, owner: &LinkOwner) {
    let exts: Vec<&str> =
        filmcraft_media::VIDEO_EXTENSIONS.iter().chain(filmcraft_media::AUDIO_EXTENSIONS).chain(filmcraft_media::STILL_EXTENSIONS).copied().collect();
    let request = PickRequest::open("relink").filter(tl!("Media"), &exts).by_reference();
    params["_locateDialog"] = json!(owner.instance);
    params["_locateEpoch"] = json!(owner.epoch);
    let hint = params.clone();
    // The hint is set before `pick`: an answer that comes before it returns clears it, and a refusal (a pick is already
    // open) puts back the hint of the pick that is open.
    let previous = app.pending_relink.replace(("media.relink".into(), hint));
    let result = app.pick_by_reference(
        request,
        move |app, picked| match picked {
            Picked::Paths(paths) => {
                app.pending_relink = None;
                if let Some(path) = paths.first() {
                    *located.lock().unwrap_or_else(PoisonError::into_inner) = Some((params, path.to_string_lossy().into_owned()));
                }
            }
            _ => app.pending_relink = None,
        },
        // The web answers by reference: the window's file intake relinks it with the pending hint.
        |app, handles| app.relink_handles(handles),
    );
    if let Err(error) = result {
        app.pending_relink = previous;
        app.ui.status = error;
    }
}

/// A Locate… the browser answered by reference (the window's file intake took the pending hint), once the web host has
/// made the file readable at `path`: the relink goes to the open Link Media dialog as a native pick's does, so one the
/// engine wants reviewed asks the Script-marks question. Gives `params` back when no Link Media dialog is open.
pub fn locate_answered(ctx: &egui::Context, mut params: Value, path: String) -> Result<(), Value> {
    let bound = params.get("_locateDialog").and_then(Value::as_u64);
    let epoch = params.get("_locateEpoch").and_then(Value::as_u64);
    let slot = super::dialogs::host(ctx).with(|h| {
        h.get::<LinkMedia>()
            .filter(|link| {
                bound.is_none_or(|instance| link.instance == instance) && epoch.is_none_or(|epoch| link.epoch == epoch) && link.alive.load(Ordering::SeqCst)
            })
            .map(|link| Arc::clone(&link.located))
    });
    let Some(slot) = slot else {
        // A dialog-owned Locate answer for a closed, replaced or other-document dialog is stale:
        // reject it instead of relinking it as a standalone command.
        return if bound.is_some() { Ok(()) } else { Err(params) };
    };
    if let Some(object) = params.as_object_mut() {
        object.remove("_locateDialog");
        object.remove("_locateEpoch");
    }
    *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some((params, path));
    ctx.request_repaint();
    Ok(())
}

/// Builds the deferred retry request for `item`. A retry that moves to another item drops the
/// primary's `confirmScriptSameFootage` and `force`, so a sibling is held to the same checks as an
/// immediately readable one; a retry of the primary item keeps both.
fn sibling_retry_params(params: &Value, item: u64) -> Value {
    let mut retry = params.clone();
    if params.get("item").and_then(Value::as_u64) != Some(item)
        && let Some(object) = retry.as_object_mut()
    {
        object.remove("confirmScriptSameFootage");
        object.remove("force");
    }
    retry["item"] = json!(item);
    retry["relinkOthers"] = json!(false);
    retry["othersItems"] = json!([]);
    retry["onlyIfMissing"] = json!(true);
    retry
}

/// Relinks `params["item"]` to `path`, retrying once a required read still loading has arrived.
/// The retry stops if the Link Media dialog that started it closes, and its result only updates
/// that same dialog instance; the engine mutation and status still stand.
fn schedule_pending_relinks(app: &mut FilmcraftApp, ctx: &egui::Context, params: &Value, rows: &[Value], owner: &LinkOwner) {
    if rows.is_empty() || !owner.alive.load(Ordering::SeqCst) {
        return;
    }
    for row in rows {
        if let (Some(item), Some(path)) = (row["item"].as_u64(), row["path"].as_str()) {
            let mut retry = sibling_retry_params(params, item);
            if let Some(alternatives) = row.get("alternatives") {
                retry["alternatives"] = alternatives.clone();
            } else if let Some(object) = retry.as_object_mut() {
                object.remove("alternatives");
            }
            relink_to(app, ctx, retry, path.to_owned(), owner.clone());
        }
    }
}

fn relink_to(app: &mut FilmcraftApp, ctx: &egui::Context, mut params: Value, path: String, owner: LinkOwner) {
    bind_relink_others(app, &mut params);
    // A sibling retry belongs to the relink that started this batch: if that primary edit is
    // undone or relinked elsewhere, the retry must not write a new edit of its own.
    if params.get("originItem").is_none()
        && let Some(item) = params.get("item").and_then(Value::as_u64)
    {
        params["originItem"] = json!(item);
        params["originPath"] = json!(path.clone());
    }
    params["path"] = json!(path);
    let ctx = ctx.clone();
    let alive = Arc::clone(&owner.alive);
    app.execute_in_document_when_loaded_guarded("media.relink", params.clone(), alive, move |app, r| {
        let mut pending = Vec::new();
        let update = match r {
            Ok(v) => {
                if let Some(rows) = v["pending"].as_array() {
                    pending.extend(rows.iter().cloned());
                }
                record_origin_tokens(&mut params, &v);
                relinked(app, &v)
            }
            Err(message) => {
                let review = message.contains(filmcraft_engine::relink::SCRIPT_MARKS_RELINK_REVIEW).then_some(params.clone());
                Update { message: Some(message), review, ..Update::default() }
            }
        };
        let host = super::dialogs::host(&ctx);
        finish(&host, &owner, update);
        schedule_pending_relinks(app, &ctx, &params, &pending, &owner);
    });
}

/// Record the origin edit's history tokens before a relink's deferred siblings are scheduled.
fn record_origin_tokens(params: &mut Value, result: &Value) {
    if params.get("originItem").is_some() && params.get("originRevision").is_none() {
        params["originRevision"] = result["revision"].clone();
        if let Some(epoch) = result.get("historyEpoch") {
            params["originHistoryEpoch"] = epoch.clone();
        }
    }
}

/// The status and the dialog's message after a relink.
fn relinked(app: &mut FilmcraftApp, result: &Value) -> Update {
    let linked = result["relinked"].as_array().map_or(0, Vec::len);
    let pending_count = result["pending"].as_array().map_or(0, Vec::len);
    app.ui.status = if pending_count == 0 {
        tlf!("Linked {n} clip(s)", n = linked)
    } else {
        tlf!("Linked {n} clip(s); {p} matching file(s) are still loading", n = linked, p = pending_count)
    };
    let review_count = result["needsReview"].as_array().map_or(0, Vec::len);
    let mut message = if review_count == 0 {
        String::new()
    } else {
        tlf!("{n} Script-linked clip(s) still need review. Select each remaining source to relink.", n = review_count)
    };
    if pending_count > 0 {
        let pending = tlf!("{n} matching file(s) are still loading. Link them again to check them.", n = pending_count);
        if !message.is_empty() {
            message.push(' ');
        }
        message.push_str(&pending);
    }
    Update { clear: true, message: Some(message), ..Update::default() }
}

/// The Script-marks question: the relink of `params` waits for the answer.
fn script_marks_prompt(params: Value, instance: u64) -> StandardPrompt {
    let path = params["path"].as_str().unwrap_or_default().to_owned();
    StandardPrompt::custom(tl!("FilmCraft cannot confirm this is the same footage used by linked Lined Script takes."))
        .instance(egui::Id::unique(("linkMedia.scriptMarks", instance)))
        .title(tl!("Review Script marks"))
        .paragraph(tl!("If it is the same footage, confirm the relink to preserve their marks. Otherwise cancel and replace the takes in Lined Script."))
        .paragraph(path)
        .button(PromptChoice::Proceed, tl!("Confirm Same Footage and Relink"))
        .button(PromptChoice::Cancel, tl!("Cancel relink"))
        .automation_key(format!("{LINK_KEY}.scriptMarks"))
        .tag(params)
}

fn answered_review(
    app: &mut FilmcraftApp,
    ctx: &egui::Context,
    answer: DialogResult<craft::ui::dialog::PromptAnswer>,
    prompt: DialogId,
    owner: &LinkOwner,
) -> Update {
    let confirmed = match answer {
        DialogResult::Ok(mut answer) if answer.choice == PromptChoice::Proceed => answer.take_tag::<Value>(),
        _ => None,
    };
    let Some(mut params) = confirmed else {
        return Update { message: Some(tl!("Relink canceled; Script marks were preserved.").into()), answered: Some(prompt), ..Update::default() };
    };
    params["confirmScriptSameFootage"] = json!(true);
    let update = match app.session.execute("media.relink", params.clone()) {
        Ok(v) => {
            let pending = v["pending"].as_array().cloned().unwrap_or_default();
            record_origin_tokens(&mut params, &v);
            let update = relinked(app, &v);
            schedule_pending_relinks(app, ctx, &params, &pending, owner);
            update
        }
        Err(e) => Update { message: Some(e.to_string()), ..Update::default() },
    };
    Update { answered: Some(prompt), ..update }
}

#[cfg(test)]
mod sibling_retry_tests {
    use super::*;

    #[test]
    fn sibling_retry_drops_force_but_primary_retry_keeps_it() {
        let params = json!({"item": 1, "force": true, "confirmScriptSameFootage": true, "relinkOthers": true});
        let sibling = sibling_retry_params(&params, 2);
        assert_eq!(sibling["item"], json!(2));
        assert!(sibling.get("force").is_none());
        assert!(sibling.get("confirmScriptSameFootage").is_none());
        let same = sibling_retry_params(&params, 1);
        assert_eq!(same["force"], json!(true));
        assert_eq!(same["confirmScriptSameFootage"], json!(true));
        assert_eq!(same["relinkOthers"], json!(false));
    }
}
