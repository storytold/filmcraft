use craft::host::{FileHandle, PickRequest, Picked};

use super::{EXPORT_SAVE_DIALOGS, FilmcraftApp, Value, json, panels};

/// The paths of an answer that names paths, as the engine's commands take them.
fn picked_paths(picked: &Picked) -> Vec<String> {
    match picked {
        Picked::Paths(paths) => paths.iter().map(|p| p.to_string_lossy().into_owned()).collect(),
        Picked::Saved { path, .. } => vec![path.to_string_lossy().into_owned()],
        _ => Vec::new(),
    }
}

/// A continuation's result: an error goes to the status line, a value is dropped.
fn report(app: &mut FilmcraftApp, result: Result<Value, String>) {
    if let Err(e) = result {
        app.ui.status = e;
    }
}

/// Forwards browser-held files through the window intake, so they reach import as dropped files do.
fn forward_handles(app: &mut FilmcraftApp, handles: Vec<FileHandle>) {
    let files = handles
        .into_iter()
        .map(|handle| craft::platform::open::DroppedFile { path: None, name: handle.name.clone(), bytes: None, handle: Some(handle) })
        .collect();
    match &app.intake {
        Some(sender) => sender.dropped(files),
        None => app.ui.status = tl!("Files can't be imported here").into(),
    }
}

/// File ▸ Import answered by reference (the browser's): the files go through the window intake into `bin` (the shown
/// Project bin without one), as picked paths do; a picked project is imported into the current one, where a dropped
/// project opens.
fn import_handles(app: &mut FilmcraftApp, handles: Vec<FileHandle>, bin: Option<Value>) {
    let bin = bin.as_ref().and_then(Value::as_u64).map_or_else(|| app.import_bin(), filmcraft_project::BinId);
    if app.intake.is_some() {
        // each picked file is known by its handle, so a drop that reaches the intake first still opens
        app.pending_import.extend(handles.iter().map(|handle| (handle.key, bin)));
    }
    forward_handles(app, handles);
}

/// File ▸ Import: imports the picked files into `bin` (the shown Project bin without one).
fn import_picked(app: &mut FilmcraftApp, picked: Picked, bin: Option<Value>) {
    let paths = picked_paths(&picked);
    if paths.is_empty() {
        return;
    }
    let bin = bin.unwrap_or_else(|| json!(app.import_bin().0));
    let r = app.session.execute("file.import", json!({"paths": paths, "bin": bin})).map_err(|e| e.to_string());
    if let Ok(v) = &r {
        if let Some(errs) = v.get("errors").and_then(Value::as_array)
            && !errs.is_empty()
        {
            app.ui.status = errs.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("; ");
        } else if let Some(presets) = v.get("presets").and_then(Value::as_array)
            && !presets.is_empty()
        {
            if !app.ui.expanded_fx.contains(&"Presets".to_string()) {
                app.ui.expanded_fx.push("Presets".to_string());
            }
            app.ui.status = tlf!("Imported {n} preset(s)", n = presets.len());
        }
    }
    report(app, r);
}

/// Runs `command` with the first picked path as `path`, sending an error to the status line.
fn run_on_first(app: &mut FilmcraftApp, picked: &Picked, command: &str, mut params: Value) {
    let Some(path) = picked_paths(picked).into_iter().next() else { return };
    params["path"] = json!(path);
    let r = app.session.execute(command, params).map_err(|e| e.to_string());
    report(app, r);
}

impl FilmcraftApp {
    // ---------------------------------------------------------------- files

    /// Where a save goes: the host's save panel answers `request`, except in a browser, which picks no
    /// save path (its file service saves through `Files::save`). There the file is written at once to
    /// `dir` in the in-memory file table, under the suggested name, and the web app hands each file
    /// written there to the browser's download or the hosting page, once.
    pub(crate) fn pick_save(
        &mut self,
        ctx: &egui::Context,
        request: PickRequest,
        dir: &str,
        then: impl FnOnce(&mut FilmcraftApp, Picked) + Send + 'static,
    ) -> Result<Value, String> {
        if !craft::host::Host::try_of_ctx(ctx).is_some_and(|host| host.files().browser_saves()) {
            return self.pick(request, then);
        }
        let suggested = request.file_name.unwrap_or_default();
        let name = std::path::Path::new(&suggested).file_name().map(|n| n.to_string_lossy().into_owned()).filter(|n| !n.trim().is_empty());
        let path = std::path::PathBuf::from(format!("{dir}/{}", name.unwrap_or_else(|| "Untitled".into())));
        then(self, Picked::Saved { path: path.clone(), file_type: None });
        Ok(json!({"path": path.to_string_lossy()}))
    }

    /// A relink pick's answer by reference (the browser's): the file goes through the window intake,
    /// which relinks it with the pick's relink hint, now bound to the file that answered.
    pub(crate) fn relink_handles(&mut self, handles: Vec<FileHandle>) {
        let hint = self.pending_relink.take();
        if self.intake.is_some()
            && let (Some(handle), Some((command, params))) = (handles.first(), hint)
        {
            self.relink_pick = Some((handle.key, command, params));
        }
        forward_handles(self, handles);
    }

    /// Destination of imports started from the currently shown Project panel view.
    pub fn import_bin(&self) -> filmcraft_project::BinId {
        panels::project::import_bin(self)
    }

    /// The Save As dialog of `file.save`, `file.saveAs` or `file.saveCopy`, then the save itself.
    ///
    /// A host that shows the dialog without blocking answers later, so work that needs the saved
    /// project goes in `after`. It runs once the dialog has answered, with the result of the save
    /// command, or `None` when the user cancelled. Without `after` an error goes to the status line.
    pub(crate) fn save_project_dialog(&mut self, ctx: &egui::Context, id: &str, after: Option<AfterSave>) -> Result<Value, String> {
        let suggested =
            if id == "file.saveCopy" { format!("{} copy.fcproj", self.session.project.name) } else { format!("{}.fcproj", self.session.project.name) };
        let cmd = if id == "file.saveCopy" { "file.saveCopy" } else { "file.saveAs" };
        let request =
            PickRequest::save("project").filter(tl!("FilmCraft Project"), &["fcproj"]).file_name(suggested).suggested_extension("fcproj").save_as(true);
        self.pick_save(ctx, request, "/projects", move |app, picked| {
            let saved = picked_paths(&picked).into_iter().next().map(|path| {
                let r = app.session.execute(cmd, json!({"path": path})).map_err(|e| e.to_string());
                match &r {
                    Ok(_) => crate::menus::saved_status(app, cmd, &path),
                    Err(e) => app.ui.status = e.clone(),
                }
                r
            });
            match (after, saved) {
                (Some(after), saved) => after(app, saved),
                (None, Some(saved)) => report(app, saved),
                (None, None) => {}
            }
        })
    }

    pub fn file_dialog(&mut self, ctx: &egui::Context, id: &str, params: &Value) -> Result<Value, String> {
        match id {
            "file.import" => {
                let exts: Vec<&str> = filmcraft_media::VIDEO_EXTENSIONS
                    .iter()
                    .chain(filmcraft_media::AUDIO_EXTENSIONS)
                    .chain(filmcraft_media::STILL_EXTENSIONS)
                    .chain(&filmcraft_engine::interchange::EXTENSIONS)
                    .chain(&["srt", "vtt", "scc", "prfpset", "fcproj"])
                    .copied()
                    .collect();
                let bin = params.get("bin").cloned();
                let handle_bin = bin.clone();
                // a system without the FilmCraft type can still show projects for import
                let request = PickRequest::open_many("import").filter(tl!("Media"), &exts).filter(tl!("All files"), &["*"]);
                self.pick_by_reference(
                    request,
                    move |app, picked| import_picked(app, picked, bin),
                    move |app, handles| import_handles(app, handles, handle_bin),
                )
            }
            // File or Project panel ▸ Import Image Sequence: choose the first numbered still.
            "file.importImageSequence" => {
                let bin = params.get("bin").cloned();
                let request = PickRequest::open("import").filter(tl!("Media"), filmcraft_media::STILL_EXTENSIONS);
                self.pick(request, move |app, picked| {
                    let bin = bin.unwrap_or_else(|| json!(app.import_bin().0));
                    run_on_first(app, &picked, "file.importImageSequence", json!({"bin": bin}));
                })
            }
            "file.saveAs" | "file.save" | "file.saveCopy" => self.save_project_dialog(ctx, id, None),
            "file.open" => {
                // where the system's type database lacks `.fcproj`, "All files" keeps saved projects reachable
                // By reference: a browser answers with the file's handle, which opens like a dropped project.
                let request = PickRequest::open("project").filter(tl!("FilmCraft Project"), &["fcproj"]).filter(tl!("All files"), &["*"]).by_reference();
                let ctx = ctx.clone();
                self.pick_by_reference(
                    request,
                    move |app, picked| {
                        let Some(path) = picked_paths(&picked).into_iter().next() else { return };
                        let r = match panels::save_prompts::ask_before_open(app, &ctx, &path, false, Vec::new()) {
                            Some(asked) => asked,
                            None => app.session.execute("file.open", json!({"path": path})).map_err(|e| e.to_string()),
                        };
                        report(app, r);
                    },
                    // a picked project opens: its handles are not in `pending_import`, so the intake opens it
                    forward_handles,
                )
            }
            "graphics.newFromFile" => {
                let exts: Vec<&str> = filmcraft_media::STILL_EXTENSIONS.iter().chain(filmcraft_media::VIDEO_EXTENSIONS).copied().collect();
                let request = PickRequest::open("import").filter(tl!("Media"), &exts);
                self.pick(request, |app, picked| run_on_first(app, &picked, "graphics.newFromFile", json!({})))
            }
            "captions.import" => {
                let request = PickRequest::open("captions").filter(tl!("Captions"), &["srt", "vtt", "scc", "mcc", "stl", "ttml", "dfxp", "xml"]);
                self.pick(request, |app, picked| {
                    if let Some(path) = picked_paths(&picked).into_iter().next() {
                        let r = panels::caption_import::import(app, &path);
                        report(app, r);
                    }
                })
            }
            _ => match EXPORT_SAVE_DIALOGS.iter().find(|(c, ..)| *c == id) {
                Some(&(_, filter, ext)) => self.export_save_dialog(ctx, id, filter, ext, params),
                None => Err(format!("no dialog for {id}")),
            },
        }
    }

    /// File ▸ Export ▸ EDL…, Final Cut Pro XML… etc. from the menus (#382): ask where to save, then
    /// run the command with that `path` and the rest of `params`.
    fn export_save_dialog(&mut self, ctx: &egui::Context, id: &str, filter: &str, ext: &str, params: &Value) -> Result<Value, String> {
        filmcraft_engine::find_command(id).map_or(Ok(()), |c| (c.enabled)(&self.session))?;
        let can_ask = craft::host::Host::try_of_ctx(ctx).is_some_and(|host| host.files().can_pick() || host.files().browser_saves());
        if !can_ask {
            return Err("no save dialog available: run the command with a `path`".into());
        }
        // Timelines are named after the sequence; a selection must not suggest the open project's file.
        let sequence = self.session.state.active_sequence.and_then(|s| self.session.project.item(s)).map(|i| i.name.clone());
        let stem = match id {
            "file.exportAle" => self.session.project.name.clone(),
            "file.exportSelectionProject" => format!("{} selection", self.session.project.name),
            _ => sequence.unwrap_or_else(|| self.session.project.name.clone()),
        };
        let stem: String = stem.chars().map(|c| if matches!(c, '/' | '\\') || c.is_control() { '-' } else { c }).collect();
        let stem = if stem.trim().is_empty() { "Untitled".to_string() } else { stem };
        let request = PickRequest::save("export")
            .filter(crate::i18n::I18N.t(crate::i18n::lang(), filter), &[ext])
            .file_name(format!("{stem}.{ext}"))
            .suggested_extension(ext);
        let p = params.as_object().cloned().unwrap_or_default();
        let id = id.to_string();
        self.pick_save(ctx, request, "/exports", move |app, picked| {
            let Some(path) = picked_paths(&picked).into_iter().next() else { return };
            let _ = export_to(app, &id, p, path);
        })
    }

    /// The Save As dialog of `file.save`, `file.saveAs` or `file.saveCopy`, then the save itself.
    ///
    /// With a host that shows dialogs without blocking, this returns `{"dialog": "open"}` before the
    /// user answers, so work that needs the saved project goes in `after`. It runs once the dialog
    /// has answered, on the same frame as the save, or at once when the host's picker is synchronous.
    pub(crate) fn save_project_dialog(&mut self, id: &str, after: Option<AfterSave>) -> Result<Value, String> {
        let suggested =
            if id == "file.saveCopy" { format!("{} copy.fcproj", self.session.project.name) } else { format!("{}.fcproj", self.session.project.name) };
        let cmd = if id == "file.saveCopy" { "file.saveCopy" } else { "file.saveAs" };
        self.pick(FileDialog::SaveProject { name: suggested }, move |app, paths| {
            let saved = paths.into_iter().next().map(|path| {
                let r = app.session.execute(cmd, json!({"path": path})).map_err(|e| e.to_string());
                match &r {
                    Ok(_) => crate::menus::saved_status(app, cmd, &path),
                    Err(e) => app.ui.status = e.clone(),
                }
                r
            });
            match after {
                Some(after) => after(app, saved),
                None => saved.unwrap_or(Ok(Value::Null)),
            }
        })
    }
}

/// Runs the export command `id` with `params` to `path`; the outcome goes to the status line.
fn export_to(app: &mut FilmcraftApp, id: &str, mut params: serde_json::Map<String, Value>, path: String) -> Result<Value, String> {
    params.insert("path".into(), json!(path));
    let r = app.session.execute(id, Value::Object(params)).map_err(|e| e.to_string());
    app.ui.status = match &r {
        Ok(_) => tlf!("Exported {path}", path),
        Err(e) => e.clone(),
    };
    r
}

/// Work that follows a save dialog. Its argument is the result of the save command, or `None` when
/// the user cancelled the dialog.
pub(crate) type AfterSave = Box<dyn FnOnce(&mut FilmcraftApp, Option<Result<Value, String>>) + Send>;

#[cfg(test)]
mod tests {
    use craft::host::{FileHandle, Wake};
    use craft::platform::open::FileIntake;
    use serde_json::json;

    use crate::FilmcraftApp;

    /// A browser pick from a bin's New Item ▸ Import names that bin; the intake imports the handles into it, as
    /// File ▸ Import's path picks do. A dropped file (another handle) is no pick, whichever batch comes first.
    #[test]
    fn browser_picked_files_keep_the_requested_bin() {
        let mut session = filmcraft_engine::Session::default();
        session.execute("file.openDemoProject", json!({})).unwrap();
        let (_intake, sender) = FileIntake::new(Wake::new(|| {}));
        let mut app = FilmcraftApp::new(session, &egui::Context::default()).with_intake(sender);
        let bin = app.session.execute("file.newBin", json!({"name": "Picked"})).unwrap()["bin"].as_u64().unwrap();
        assert_ne!(app.import_bin().0, bin, "the request names a bin other than the shown one");
        let handle = FileHandle { name: "clip.mp4".into(), size: 1, key: 7 };
        super::import_handles(&mut app, vec![handle], Some(json!(bin)));
        assert_eq!(app.take_pending_import(8), None, "a dropped file is no pick");
        assert_eq!(app.take_pending_import(7), Some(filmcraft_project::BinId(bin)));
        assert_eq!(app.take_pending_import(7), None, "taken once");
    }

    /// A Locate pick's relink hint belongs to the file that answers the pick: a file dropped while the pick is open
    /// imports (its batch leaves the hint alone), and the answer relinks once.
    #[test]
    fn locate_hint_relinks_only_the_file_that_answered() {
        let (_intake, sender) = FileIntake::new(Wake::new(|| {}));
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default(), &egui::Context::default()).with_intake(sender);
        app.pending_relink = Some(("media.relink".into(), json!({"item": 3})));
        assert_eq!(app.take_relink_pick(8), None, "a drop while the pick is open is no answer");
        assert!(app.pending_relink.is_some(), "the open pick keeps its hint");
        app.relink_handles(vec![FileHandle { name: "clip.mp4".into(), size: 1, key: 7 }]);
        assert_eq!(app.pending_relink, None, "the pick is answered");
        assert_eq!(app.take_relink_pick(8), None, "another file of the same or a later batch imports");
        assert_eq!(app.take_relink_pick(7), Some(("media.relink".into(), json!({"item": 3}))));
        assert_eq!(app.take_relink_pick(7), None, "taken once");
    }
}
