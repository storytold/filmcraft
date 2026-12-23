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
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use craft::browse::thumbs::{DecodeRequest, DecodedThumb, FileThumbSource, ThumbDecoder, ThumbError};
use craft::browse::ui::relink::{
    Candidate, CandidateProblem, FileInfo, FolderEntry, Link, LinkFiles, LinkIdentity, RelinkCriterion, RelinkDialog, RelinkFlow, RelinkOptions, RelinkOutcome,
    RelinkRequest, RelinkRow, RelinkSearchLine, RelinkWords,
};
use craft::host::queue::Cancel;
use craft::host::{PickRequest, Picked};
use craft::theme::variant::Tone;
use craft::ui::contract::{Bind, Politeness, announce};
use craft::ui::dialog::{DialogId, DialogResult, DialogStack, PromptChoice, StackDialog, StandardPrompt, dialog_id};
use craft::ui::patterns::form_dialogs::{DialogFields, HostedParamDialog, Param, ParamDialog, ParamKind, ParamResult};
use craft::ui::runtime::env::Label;
use filmcraft_engine::relink::{FolderIndex, SEARCH_LIMIT, index_folder_until, search_index};
use serde_json::{Value, json};

use crate::FilmcraftApp;

fn mb(b: u64) -> String {
    if b >= 1 << 30 { format!("{:.2} GB", b as f64 / (1u64 << 30) as f64) } else { format!("{:.1} MB", b as f64 / (1u64 << 20) as f64) }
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
                        let params = json!({"items": items, "paths": paths, "byName": true, "partial": true});
                        let result = app.session.execute("media.attachProxies", params).map_err(|e| e.to_string());
                        super::info_dialogs::proxy_results(app, &ctx, items.len(), result);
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
                            if let Some(path) = paths.first()
                                && let Err(e) = app.session.execute(&command, json!({"item": item.0, "path": path.to_string_lossy()}))
                            {
                                app.ui.status = e.to_string();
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

/// A Link Media search under way (#3937). Walking the chosen folder (up to [`SEARCH_LIMIT`] files) is the slow part, a
/// long wait on a network volume, so it runs on another thread while the window keeps drawing. The files it lists are
/// checked as candidates on the UI thread, as `media.search` checks them. Dropping the search (the dialog closed, or
/// another search replaced it) stops the walk.
struct FolderWalk {
    /// The folder walked, as the dialog gave it.
    folder: String,
    /// The files found, once the walk is over.
    done: Arc<Mutex<Option<FolderIndex>>>,
    stop: Arc<AtomicBool>,
}

impl FolderWalk {
    fn start(ctx: &egui::Context, folder: String) -> std::io::Result<Self> {
        let walk = Self { folder: folder.clone(), done: Arc::default(), stop: Arc::default() };
        let (done, stop, ctx) = (Arc::clone(&walk.done), Arc::clone(&walk.stop), ctx.clone());
        let run = move || {
            if let Some(index) = index_folder_until(&PathBuf::from(folder), SEARCH_LIMIT, &stop) {
                *done.lock().unwrap_or_else(PoisonError::into_inner) = Some(index);
                ctx.request_repaint();
            }
        };
        #[cfg(not(target_arch = "wasm32"))]
        std::thread::Builder::new().name("filmcraft-link-search".into()).spawn(run)?;
        #[cfg(target_arch = "wasm32")]
        run();
        Ok(walk)
    }
}

impl Drop for FolderWalk {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// FilmCraft's Link Media: the relink dialog, the items left offline in it, and the search, Locate and review in flight.
pub(crate) struct LinkMedia {
    dialog: RelinkDialog<u64>,
    /// Items the user left offline in this dialog; their rows are not listed.
    skipped: Vec<u64>,
    located: Located,
    /// The folder a search is walking.
    walk: Option<FolderWalk>,
    /// The open Script-marks question.
    review: Option<DialogId>,
    /// The last search was stopped before its walk ended, so its folder wasn't searched.
    stopped: bool,
    /// What the dialog's words were last written for: the row count, and where the last search stands.
    worded: (usize, Walk),
}

/// Where the last search stands, for the words of an empty candidate list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Walk {
    /// None yet, or its walk is over: the dialog's own words fit.
    Over,
    /// It is walking its folder.
    Under,
    /// It was stopped before the walk ended: nothing was looked for, so nothing is missing.
    Stopped,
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

/// FilmCraft's words for the dialog: its message counts the clips left, and while a search walks its folder the empty
/// candidate list says so, whether or not the row changed since it began. After a search that was stopped, the list asks
/// for a search again; "No candidates found" would be about a folder that wasn't searched.
fn link_words(rows: usize, walk: Walk) -> RelinkWords {
    let mut words = RelinkWords::default();
    words.message = Label::from(tlf!("{n} clip(s) can't find their media. Locate them, search a folder, or leave them offline.", n = rows));
    words.match_heading = Label::from(tl!("Match file properties:"));
    words.no_candidates = Label::from(tl!("No candidates yet — Search a folder or Locate the file."));
    words.offline = Label::from(tl!("Offline"));
    words.offline_all = Label::from(tl!("Offline All"));
    match walk {
        Walk::Over => {}
        Walk::Under => {
            words.no_candidates = Label::from(tl!("Searching…"));
            words.not_found = Label::from(tl!("Searching…"));
        }
        Walk::Stopped => words.not_found = words.no_candidates.clone(),
    }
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
        let worded = (rows.len(), Walk::Over);
        let dialog = RelinkDialog::new(rows, Arc::new(EngineReads), options).automation_key(LINK_KEY).words(link_words(worded.0, worded.1)).preview(preview);
        LinkMedia { dialog, skipped, located: Located::default(), walk: None, review: None, stopped: false, worded }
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

    /// Writes the dialog's words again when the rows left or the search changed.
    fn reword(&mut self) {
        let walk = match self.walk {
            Some(_) => Walk::Under,
            None if self.stopped => Walk::Stopped,
            None => Walk::Over,
        };
        let now = (self.dialog.rows().len(), walk);
        if self.worded != now {
            self.worded = now;
            self.dialog.set_words(link_words(now.0, now.1));
        }
    }

    /// Stops a search whose folder is no longer the one in the dialog: its files would be shown as the new folder's.
    fn drop_stale_walk(&mut self) {
        let folder = self.dialog.folder().trim();
        self.stopped |= self.walk.take_if(|walk| walk.folder != folder).is_some();
    }

    /// The files a search found, once its walk is over, with the `media.search` params that check them for the row
    /// selected now: the walk lists the folder whatever row it was started for.
    fn take_found(&mut self) -> Option<(Value, FolderIndex)> {
        let index = self.walk.as_ref()?.done.lock().unwrap_or_else(PoisonError::into_inner).take()?;
        self.walk = None;
        self.reword();
        let row = self.dialog.rows().get(self.dialog.selected_row()?)?;
        let item = row.link.key;
        let mut params = self.params();
        params["item"] = json!(item);
        params["exactName"] = json!(self.dialog.options().exact_names);
        Some((params, index))
    }

    fn apply(&mut self, update: Update) {
        let found = update.found.is_some();
        if update.clear {
            self.dialog.set_candidates(Vec::new(), None);
        }
        if let Some((candidates, selected)) = update.found {
            self.dialog.set_candidates(candidates, selected);
        }
        // A search clears the message when it begins, so one shown when it ends is newer (a file located meanwhile): it
        // stays.
        if let Some(message) = update.message
            && (!found || self.dialog.message().is_empty())
        {
            self.dialog.set_message(message);
        }
        if let Some(item) = update.skip {
            self.skipped.push(item);
        }
        if update.stop_walk {
            self.walk = None;
            self.stopped = true;
        }
        if let Some(walk) = update.walk {
            self.walk = Some(walk);
            self.stopped = false;
        }
        self.reword();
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
        self.dialog.cancelled(ctx);
        *self.located.lock().unwrap_or_else(PoisonError::into_inner) = None;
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
    /// A search that began: the walk of its folder.
    walk: Option<FolderWalk>,
    /// A search that couldn't begin still ends the one before it.
    stop_walk: bool,
    /// A relink the engine wants reviewed: its params.
    review: Option<Value>,
    /// The Script-marks question was answered.
    answered: bool,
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
        link.dialog.set_rows(rows);
        link.drop_stale_walk();
        link.reword();
        let located = link.located.lock().unwrap_or_else(PoisonError::into_inner).take();
        Some((link.dialog.take_request(), located, link.params(), Arc::clone(&link.located), link.review, link.take_found()))
    });
    let Some((request, located, params, slot, review, found)) = work else { return };
    let mut updates = Vec::new();
    if let Some(id) = review
        && let Some(answer) = host.with(|h| h.take_by_id::<StandardPrompt>(id))
    {
        updates.push(answered_review(app, answer));
    }
    if let Some((params, index)) = found {
        let update = searched(search_index(&app.session, &params, &index));
        if let Some((candidates, _)) = &update.found {
            // The dialog announced "Searching…" when the search began; the end is announced here.
            let words = link_words(0, Walk::Over);
            let end = if candidates.is_empty() { words.not_found } else { words.search_done };
            announce(ctx, end.as_str(), Politeness::Polite);
        }
        updates.push(update);
    }
    if let Some((params, path)) = located {
        updates.push(relink_to(app, params, path));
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
        updates.push(run_link_request(app, ctx, request, params, slot));
    }
    for update in updates {
        finish(&host, update);
    }
}

/// Writes `update` into the dialog and opens the Script-marks question when it asks one.
fn finish(host: &craft::ui::shell::WindowDialogs, mut update: Update) {
    let review = update.review.take();
    host.with(|h| {
        let Some(link) = h.get_mut::<LinkMedia>() else { return };
        if update.answered {
            link.review = None;
        }
        link.apply(update);
        if let Some(params) = review {
            let id = h.open_child(script_marks_prompt(params), dialog_id(LINK_KEY));
            if let Some(link) = h.get_mut::<LinkMedia>() {
                link.review = Some(id);
            }
        }
    });
}

fn run_link_request(app: &mut FilmcraftApp, ctx: &egui::Context, request: RelinkRequest<u64>, mut params: Value, slot: Located) -> Update {
    match request {
        RelinkRequest::Search { folder, .. } => search(ctx, folder),
        RelinkRequest::Locate { key, .. } => {
            params["item"] = json!(key);
            locate(app, params, slot);
            Update::default()
        }
        RelinkRequest::Link { key, path, .. } => {
            params["item"] = json!(key);
            relink_to(app, params, path.to_string_lossy().into_owned())
        }
        RelinkRequest::Offline { key, .. } => match app.session.execute("media.makeOffline", json!({"items": [key]})) {
            Ok(_) => Update { clear: true, skip: Some(key), ..Update::default() },
            Err(e) => Update { message: Some(e.to_string()), ..Update::default() },
        },
        // `poll_link_media` runs Offline All and closes the dialog.
        _ => Update::default(),
    }
}

/// Begins a search: the folder is walked on another thread, and `take_found` hands its files over when it is done.
fn search(ctx: &egui::Context, folder: String) -> Update {
    began(FolderWalk::start(ctx, folder))
}

/// What a search leaves in the dialog when it begins, or when its thread can't start. Either way the search before it
/// is over; one that can't start leaves the candidates an earlier search found.
fn began(walk: std::io::Result<FolderWalk>) -> Update {
    match walk {
        Ok(walk) => Update { clear: true, message: Some(String::new()), walk: Some(walk), ..Update::default() },
        Err(e) => Update { message: Some(e.to_string()), stop_walk: true, ..Update::default() },
    }
}

/// The candidates of a search, or why there are none.
fn searched(result: filmcraft_engine::Result<Value>) -> Update {
    match result {
        Ok(v) => {
            let candidates: Vec<Candidate> = v["results"][0]["candidates"]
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
            let selected = candidates.iter().position(|c| c.ok);
            let message = candidates.is_empty().then(|| tl!("Nothing found with that name.").into());
            Update { found: Some((candidates, selected)), message, ..Update::default() }
        }
        Err(e) => Update { message: Some(e.to_string()), ..Update::default() },
    }
}

/// Asks for the file of `params["item"]`: the answer reaches the dialog's `located` slot and `poll_link_media` relinks it.
fn locate(app: &mut FilmcraftApp, params: Value, located: Located) {
    let exts: Vec<&str> =
        filmcraft_media::VIDEO_EXTENSIONS.iter().chain(filmcraft_media::AUDIO_EXTENSIONS).chain(filmcraft_media::STILL_EXTENSIONS).copied().collect();
    let request = PickRequest::open("relink").filter(tl!("Media"), &exts).by_reference();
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
pub fn locate_answered(ctx: &egui::Context, params: Value, path: String) -> Result<(), Value> {
    let Some(slot) = super::dialogs::host(ctx).with(|h| h.get::<LinkMedia>().map(|link| Arc::clone(&link.located))) else { return Err(params) };
    *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some((params, path));
    ctx.request_repaint();
    Ok(())
}

/// Relinks `params["item"]` to `path`.
fn relink_to(app: &mut FilmcraftApp, mut params: Value, path: String) -> Update {
    params["path"] = json!(path);
    match app.session.execute("media.relink", params.clone()) {
        Ok(v) => relinked(app, &v),
        Err(e) => {
            let message = e.to_string();
            let review = message.contains(filmcraft_engine::relink::SCRIPT_MARKS_RELINK_REVIEW).then_some(params);
            Update { message: Some(message), review, ..Update::default() }
        }
    }
}

/// The status and the dialog's message after a relink.
fn relinked(app: &mut FilmcraftApp, result: &Value) -> Update {
    app.ui.status = tlf!("Linked {n} clip(s)", n = result["relinked"].as_array().map_or(0, Vec::len));
    let review_count = result["needsReview"].as_array().map_or(0, Vec::len);
    let message = if review_count == 0 {
        String::new()
    } else {
        tlf!("{n} Script-linked clip(s) still need review. Select each remaining source to relink.", n = review_count)
    };
    Update { clear: true, message: Some(message), ..Update::default() }
}

/// The Script-marks question: the relink of `params` waits for the answer.
fn script_marks_prompt(params: Value) -> StandardPrompt {
    let path = params["path"].as_str().unwrap_or_default().to_owned();
    StandardPrompt::custom(tl!("FilmCraft cannot confirm this is the same footage used by linked Lined Script takes."))
        .title(tl!("Review Script marks"))
        .paragraph(tl!("If it is the same footage, confirm the relink to preserve their marks. Otherwise cancel and replace the takes in Lined Script."))
        .paragraph(path)
        .button(PromptChoice::Proceed, tl!("Confirm Same Footage and Relink"))
        .button(PromptChoice::Cancel, tl!("Cancel relink"))
        .automation_key(format!("{LINK_KEY}.scriptMarks"))
        .tag(params)
}

fn answered_review(app: &mut FilmcraftApp, answer: DialogResult<craft::ui::dialog::PromptAnswer>) -> Update {
    let confirmed = match answer {
        DialogResult::Ok(mut answer) if answer.choice == PromptChoice::Proceed => answer.take_tag::<Value>(),
        _ => None,
    };
    let Some(mut params) = confirmed else {
        return Update { message: Some(tl!("Relink canceled; Script marks were preserved.").into()), answered: true, ..Update::default() };
    };
    params["confirmScriptSameFootage"] = json!(true);
    let update = match app.session.execute("media.relink", params) {
        Ok(v) => relinked(app, &v),
        Err(e) => Update { message: Some(e.to_string()), ..Update::default() },
    };
    Update { answered: true, ..update }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dialog() -> LinkMedia {
        let rows = [(1, "/old/Day.mov"), (2, "/old/Night.mov")]
            .map(|(item, path)| {
                let link = Link { key: item, name: format!("{item}.mov"), stored: path.to_owned(), identity: None, page: None, embedded: false };
                RelinkRow::new(link, format!("clip {item}"), "Missing")
            })
            .into_iter()
            .collect();
        LinkMedia::new(rows, Vec::new(), &FilmcraftApp::new(filmcraft_engine::Session::default(), &egui::Context::default()))
    }

    /// A search whose walk is over, and its stop flag.
    fn walked() -> (FolderWalk, Arc<AtomicBool>) {
        let index = FolderIndex::from([("night.mov".to_owned(), vec![PathBuf::from("/media/Night.mov")])]);
        let stop = Arc::<AtomicBool>::default();
        (FolderWalk { folder: "/media".into(), done: Arc::new(Mutex::new(Some(index))), stop: Arc::clone(&stop) }, stop)
    }

    /// The files are checked for the row selected when the walk ends, not the one it was started for (#3937).
    #[test]
    fn a_finished_walk_is_checked_for_the_row_selected_now() {
        let mut link = dialog();
        link.apply(Update { walk: Some(walked().0), ..Update::default() });
        assert_eq!(link.worded, (2, Walk::Under), "the dialog says it is searching");
        assert!(link.dialog.select_row(1));
        let (params, index) = link.take_found().expect("the walk is over");
        assert_eq!(params["item"], json!(2));
        assert_eq!(index.len(), 1);
        assert_eq!(link.worded, (2, Walk::Over), "and stops saying so");
        assert!(link.walk.is_none() && link.take_found().is_none(), "a finished walk is read once");
    }

    /// Search only begins the walk: it answers with no candidates, and the window goes on drawing.
    #[test]
    fn a_search_leaves_its_candidates_for_when_the_walk_ends() {
        let update = search(&egui::Context::default(), "/nowhere".into());
        assert!(update.walk.is_some() && update.found.is_none() && update.clear);
    }

    /// Choosing another folder before the walk ends drops it: its files aren't the new folder's.
    #[test]
    fn choosing_another_folder_stops_the_walk() {
        let mut link = dialog();
        let (walk, stop) = walked();
        link.dialog.set_folder(" /media ");
        link.apply(Update { walk: Some(walk), ..Update::default() });
        link.drop_stale_walk();
        assert!(link.walk.is_some(), "the folder is the one searched, spaces around it aside");
        link.dialog.set_folder("/other");
        link.drop_stale_walk();
        link.reword();
        assert!(stop.load(Ordering::Relaxed) && link.take_found().is_none());
        assert_eq!(link.worded, (2, Walk::Stopped), "the dialog no longer says it is searching");
        link.apply(Update { walk: Some(walked().0), ..Update::default() });
        assert_eq!(link.worded, (2, Walk::Under), "until the next search");
    }

    /// An empty list after a search that was stopped asks for a search; it doesn't say the new folder has no candidates.
    #[test]
    fn a_stopped_search_doesnt_say_nothing_was_found() {
        let words = |walk| {
            let words = link_words(2, walk);
            (words.no_candidates.as_str().to_owned(), words.not_found.as_str().to_owned())
        };
        let ((ask, nothing), stopped) = (words(Walk::Over), words(Walk::Stopped));
        assert_ne!(ask, nothing);
        assert_eq!(stopped, (ask.clone(), ask));
    }

    /// A search whose thread can't start says so, and the one before it doesn't bring its files later.
    #[test]
    fn a_search_that_cant_start_ends_the_one_before_it() {
        let mut link = dialog();
        let (walk, stop) = walked();
        link.apply(Update { walk: Some(walk), ..Update::default() });
        link.apply(began(Err(std::io::Error::other("no threads left"))));
        assert!(stop.load(Ordering::Relaxed) && link.take_found().is_none());
        assert_eq!((link.dialog.message(), link.worded), ("no threads left", (2, Walk::Stopped)));
        // What an earlier search found stays.
        let found = Candidate { path: "/media/Day.mov".into(), ok: true, same_file: None, problems: Vec::new(), identity: None, score: 0 };
        link.apply(Update { found: Some((vec![found], Some(0))), ..Update::default() });
        link.apply(began(Err(std::io::Error::other("no threads left"))));
        assert_eq!(link.dialog.candidates().len(), 1);
    }

    #[test]
    fn a_new_search_and_closing_the_dialog_stop_the_walk() {
        let mut link = dialog();
        let ((first, first_stop), (second, second_stop)) = (walked(), walked());
        link.apply(Update { walk: Some(first), ..Update::default() });
        assert!(!first_stop.load(Ordering::Relaxed));
        link.apply(Update { walk: Some(second), ..Update::default() });
        assert!(first_stop.load(Ordering::Relaxed) && !second_stop.load(Ordering::Relaxed));
        drop(link);
        assert!(second_stop.load(Ordering::Relaxed));
    }
}
