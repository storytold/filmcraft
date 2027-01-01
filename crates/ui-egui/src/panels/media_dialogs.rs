//! Media management dialogs: Link Media (craft-browse's relink dialog, the engine running its actions), Make Offline,
//! Replace From Folder, Create Proxies and Project Manager (hosted forms). Their actions run engine commands
//! (`media.*`, `file.projectManager`).
//!
//! Automation ids:
//! - Link Media: `linkMedia.row.<n>`, `linkMedia.match.<fileName|extension|clipId|duration|mediaStart|metadata>`,
//!   `linkMedia.alignTimecode`, `linkMedia.relinkOthers`, `linkMedia.folder`, `linkMedia.browse`,
//!   `linkMedia.exactName`, `linkMedia.search`, `linkMedia.candidate.<n>`, `linkMedia.preview`,
//!   `linkMedia.link`, `linkMedia.locate`, `linkMedia.offline`, `linkMedia.offlineAll`, `linkMedia.cancel`.
//! - Make Offline: `makeOffline.deleteFiles.keep`, `makeOffline.deleteFiles.delete`, `makeOffline.ok`, `makeOffline.cancel`.
//! - Replace From Folder: `replaceFromFolder.folder`, `replaceFromFolder.folder.browse`, `replaceFromFolder.find`, `replaceFromFolder.pair.<item>`,
//!   `replaceFromFolder.ok`, `replaceFromFolder.cancel`.
//! - Create Proxies: `proxies.preset.<id>`, `proxies.destination`, `proxies.destination.browse`, `proxies.ok`, `proxies.cancel`.
//! - Project Manager: `pm.seq.<id>`, `pm.mode.<collect|consolidate>`, `pm.preset.<id>`, `pm.excludeUnused`,
//!   `pm.handles`, `pm.includeProxies`, `pm.includePreviews`, `pm.destination`, `pm.destination.browse`,
//!   `pm.calculate`, `pm.sizes`, `pm.ok`, `pm.cancel`.

use std::path::PathBuf;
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
        "media.replaceFromFolder" => Some(enabled(app, id).and_then(|_| {
            // The selected clips, or every clip of the project when none is selected; the dialog keeps to them.
            let selected = file_clips(app);
            let all = selected.is_empty();
            let project = &app.session.project;
            let file = |item: &filmcraft_project::ProjectItem| match item.as_media().map(|m| &m.media) {
                Some(filmcraft_project::MediaRef::File { path }) => Some(path.clone()),
                _ => None,
            };
            let items: Vec<u64> = if all { project.items.values().filter(|item| file(item).is_some()).map(|item| item.id.0).collect() } else { selected };
            let count = items.len();
            // Re-renders are most often written next to the files they replace: the dialog opens on that folder.
            let folder = items
                .first()
                .and_then(|id| project.item(filmcraft_project::ItemId(*id)).and_then(file))
                .and_then(|path| std::path::Path::new(&path).parent().map(|dir| dir.to_string_lossy().into_owned()))
                .unwrap_or_default();
            let found = Arc::new(Mutex::new(Replacements::not_read(&folder)));
            let form = HostedParamDialog::command(ctx, "replaceFromFolder", DialogFields::new(), {
                let (found, folder) = (found.clone(), folder.clone());
                move |fields| {
                    let found = found.lock().unwrap_or_else(PoisonError::into_inner);
                    let clips = if all {
                        tlf!("All {n} clip(s) of the project are looked up.", n = count)
                    } else {
                        tlf!("{n} selected clip(s) are looked up.", n = count)
                    };
                    let mut rows = vec![
                        Param::content_line("count", clips).full_width(),
                        Param::section(tl!("Folder With the New Files")),
                        Param::new("folder", tl!("Folder"), ParamKind::text(folder.clone()))
                            .browse(craft::ui::runtime::requests::PathKind::Folder)
                            .hide_caption(),
                        Param::read_only_text("found", "", found.summary.clone()).hide_caption().action("find", tl!("Find New Files")),
                    ];
                    let (replace, refused): (Vec<&Replacement>, Vec<&Replacement>) = found.rows.iter().partition(|row| row.problems.is_empty());
                    if !replace.is_empty() {
                        rows.push(Param::section(tl!("Replace")));
                        rows.extend(replace.iter().map(|row| Param::new(row.key(), row.pair(), ParamKind::bool(found.ticked()))));
                    }
                    if !refused.is_empty() {
                        rows.push(Param::section(tl!("Not Replaced")));
                        rows.extend(refused.iter().map(|row| Param::read_only_text(format!("refused.{}", row.item), row.pair(), row.problems.join("; "))));
                    }
                    let any = replace.iter().any(|row| fields.bool(&row.key()).unwrap_or(found.ticked()));
                    ParamDialog::command("replaceFromFolder", tl!("Replace From Folder"), rows)
                        .values(Bind::bound(fields))
                        .ok_enabled(any)
                        .shaped(super::command_forms::width(super::command_forms::MENU_DIALOG))
                }
            });
            let owner = ReplaceFromFolderForm { items, epoch: app.session.document_epoch, folder, looked_in: None, found };
            super::command_forms::open(app, ctx, form, Box::new(owner))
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

/// One clip and the newer file Replace From Folder found for it.
struct Replacement {
    item: u64,
    /// The file the clip reads now, and the one found for it.
    name: String,
    to_name: String,
    to: String,
    /// Why the found file does not replace the clip's; empty when it does.
    problems: Vec<String>,
}

impl Replacement {
    /// The key of the pair's checkbox.
    fn key(&self) -> String {
        format!("pair.{}", self.item)
    }

    /// The pair as its row names it: the old file and the new one.
    fn pair(&self) -> String {
        // a re-render that kept the name: its folder tells it from the file in use
        let folder = std::path::Path::new(&self.to).parent().and_then(|dir| dir.file_name()).filter(|_| self.name == self.to_name);
        match folder {
            Some(folder) => format!("{} → {}/{}", self.name, folder.to_string_lossy(), self.to_name),
            None => format!("{} → {}", self.name, self.to_name),
        }
    }
}

/// What Replace From Folder found in the folder it last looked in, and the line that sums it up.
#[derive(Default)]
struct Replacements {
    rows: Vec<Replacement>,
    summary: String,
    /// The folder holds more files than were read: a newer version may be among the others.
    cut: bool,
}

impl Replacements {
    /// Whether a pair starts ticked: not when the folder was not read whole, as the file it names may not be the
    /// newest then. The user ticks what they have checked.
    fn ticked(&self) -> bool {
        !self.cut
    }

    /// No list yet: `folder` is read when the user asks for it, as a folder is walked and its files are opened,
    /// which holds the window for a large one.
    fn not_read(folder: &str) -> Self {
        let summary = if folder.is_empty() { tl!("Choose the folder that holds the new files.") } else { tl!("This folder has not been read yet.") };
        Self { rows: Vec::new(), summary: summary.to_string(), cut: false }
    }

    /// A dry run of `media.replaceFromFolder` for `items` in `folder`.
    fn find(app: &mut FilmcraftApp, items: &[u64], folder: &str) -> Self {
        if folder.is_empty() {
            return Self::not_read(folder);
        }
        let folder = filmcraft_engine::export_tools::expand_home(folder);
        let listed = match app.session.execute("media.replaceFromFolder", json!({"items": items, "folder": folder, "dryRun": true})) {
            Ok(listed) => listed,
            Err(error) => return Self { rows: Vec::new(), summary: error.to_string(), cut: false },
        };
        let text = |row: &Value, key: &str| row[key].as_str().unwrap_or_default().to_owned();
        let rows: Vec<Replacement> = listed["pairs"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|row| Replacement {
                item: row["item"].as_u64().unwrap_or_default(),
                name: text(row, "name"),
                to_name: text(row, "toName"),
                to: text(row, "to"),
                problems: row["problems"].as_array().into_iter().flatten().filter_map(|p| p.as_str().map(str::to_owned)).collect(),
            })
            .collect();
        let replace = rows.iter().filter(|row| row.problems.is_empty()).count();
        let refused = rows.len() - replace;
        let none = listed["unmatched"].as_array().map_or(0, Vec::len);
        // only the counts that have something to say
        let mut parts = Vec::new();
        if replace > 0 {
            parts.push(tlf!("{n} to replace", n = replace));
        }
        if refused > 0 {
            parts.push(tlf!("{n} not replaced", n = refused));
        }
        if none > 0 {
            parts.push(tlf!("{n} with no newer file", n = none));
        }
        let mut summary = if rows.is_empty() { tl!("This folder has no newer file for these clips.").to_string() } else { parts.join(", ") };
        let cut = listed["truncated"].as_bool().unwrap_or(false);
        if cut {
            summary.push_str(". ");
            summary
                .push_str(tl!("Only the first 20,000 files of this folder were read: a newer file may be among the others. Choose a folder with fewer files."));
        }
        Self { rows, summary, cut }
    }
}

struct ReplaceFromFolderForm {
    /// The clips the dialog opened for.
    items: Vec<u64>,
    /// The document those clips are of: another project opened meanwhile closes the dialog.
    epoch: u64,
    /// The folder the dialog opened on, which the field holds until it is edited.
    folder: String,
    /// The folder the list on screen was made from; none while no folder has been read, or the field names another.
    looked_in: Option<String>,
    found: Arc<Mutex<Replacements>>,
}

impl ReplaceFromFolderForm {
    /// Make the list for `folder`.
    fn look_in(&mut self, app: &mut FilmcraftApp, folder: String) {
        *self.found.lock().unwrap_or_else(PoisonError::into_inner) = Replacements::find(app, &self.items, &folder);
        self.looked_in = Some(folder);
    }
}

impl super::command_forms::FormOwner for ReplaceFromFolderForm {
    fn each_pass(&mut self, app: &mut FilmcraftApp, _: &egui::Context, form: &mut HostedParamDialog) -> super::command_forms::ActionDone {
        if app.session.document_epoch != self.epoch {
            return super::command_forms::ActionDone::Close;
        }
        // a list is of the folder that was read: once the field names another, it goes
        let folder = form.fields().text("folder").unwrap_or(&self.folder).trim().to_owned();
        if self.looked_in.as_ref().is_some_and(|read| *read != folder) {
            *self.found.lock().unwrap_or_else(PoisonError::into_inner) = Replacements::not_read(&folder);
            self.looked_in = None;
        }
        super::command_forms::ActionDone::Stay
    }

    fn action(&mut self, app: &mut FilmcraftApp, form: &mut HostedParamDialog, id: &str) -> super::command_forms::ActionDone {
        if id == "find" {
            let folder = form.fields().text("folder").unwrap_or(&self.folder).trim().to_owned();
            self.look_in(app, folder);
        }
        super::command_forms::ActionDone::Stay
    }

    fn accept(&mut self, app: &mut FilmcraftApp, _: &egui::Context, result: &ParamResult) -> super::command_forms::Accepted {
        // OK with no list of the folder the field names: nothing is replaced from a folder that was not read
        let folder = result.fields.text("folder").unwrap_or(&self.folder).trim().to_owned();
        if self.looked_in.as_deref() != Some(folder.as_str()) {
            return super::command_forms::Accepted::Refused(tl!("Press Find New Files to read this folder first.").to_string());
        }
        // exactly the pairs the list showed ticked
        let pairs: Vec<Value> = {
            let found = self.found.lock().unwrap_or_else(PoisonError::into_inner);
            let ticked = |row: &&Replacement| row.problems.is_empty() && result.fields.bool(&row.key()).unwrap_or(found.ticked());
            found.rows.iter().filter(ticked).map(|row| json!({"item": row.item, "path": row.to})).collect()
        };
        let asked = pairs.len();
        match app.session.execute("media.replaceFromFolder", json!({"pairs": pairs})) {
            Ok(done) => {
                let replaced = done["replaced"].as_array().map_or(0, Vec::len);
                let refused = asked.saturating_sub(replaced);
                app.ui.status = if refused == 0 {
                    tlf!("Replaced the file of {replaced} clip(s)", replaced)
                } else {
                    tlf!("Replaced the file of {replaced} clip(s); {refused} not replaced", replaced, refused)
                };
                super::command_forms::Accepted::Close
            }
            Err(error) => super::command_forms::Accepted::Refused(error.to_string()),
        }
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

/// FilmCraft's Link Media: the relink dialog, the items left offline in it, and the Locate and review in flight.
pub(crate) struct LinkMedia {
    dialog: RelinkDialog<u64>,
    /// Items the user left offline in this dialog; their rows are not listed.
    skipped: Vec<u64>,
    located: Located,
    /// The open Script-marks question.
    review: Option<DialogId>,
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
        LinkMedia { dialog, skipped, located: Located::default(), review: None, counted }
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
        if link.counted != rows.len() {
            link.counted = rows.len();
            link.dialog.set_words(link_words(rows.len()));
        }
        link.dialog.set_rows(rows);
        let located = link.located.lock().unwrap_or_else(PoisonError::into_inner).take();
        Some((link.dialog.take_request(), located, link.params(), Arc::clone(&link.located), link.review))
    });
    let Some((request, located, params, slot, review)) = work else { return };
    let mut updates = Vec::new();
    if let Some(id) = review
        && let Some(answer) = host.with(|h| h.take_by_id::<StandardPrompt>(id))
    {
        updates.push(answered_review(app, answer));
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
        updates.push(run_link_request(app, request, params, slot));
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

fn run_link_request(app: &mut FilmcraftApp, request: RelinkRequest<u64>, mut params: Value, slot: Located) -> Update {
    match request {
        RelinkRequest::Search { key, folder, exact_names, .. } => {
            params["folder"] = json!(folder);
            params["item"] = json!(key);
            params["exactName"] = json!(exact_names);
            search(app, params)
        }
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

fn search(app: &mut FilmcraftApp, params: Value) -> Update {
    match app.session.execute("media.search", params) {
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
            let message = if candidates.is_empty() { tl!("Nothing found with that name.").into() } else { String::new() };
            Update { found: Some((candidates, selected)), message: Some(message), ..Update::default() }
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
