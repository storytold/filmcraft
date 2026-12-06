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

/// File ▸ Import: imports the picked files into `bin` (the shown Project bin without one).
fn import_picked(app: &mut FilmcraftApp, picked: Picked, bin: Option<Value>) {
    if let Picked::Handles(handles) = picked {
        // a picked project is imported into the current one, where a dropped project opens; the files go into the
        // bin the request named, as picked paths do
        let bin = bin.as_ref().and_then(Value::as_u64).map_or_else(|| app.import_bin(), filmcraft_project::BinId);
        if app.intake.is_some() {
            // each picked file is known by its handle, so a drop that reaches the intake first still opens
            app.pending_import.extend(handles.iter().map(|handle| (handle.key, bin)));
        }
        return forward_handles(app, handles);
    }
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
fn run_on_first(app: &mut FilmcraftApp, picked: &Picked, command: &str) {
    let Some(path) = picked_paths(picked).into_iter().next() else { return };
    let r = app.session.execute(command, json!({"path": path})).map_err(|e| e.to_string());
    report(app, r);
}

impl FilmcraftApp {
    // ---------------------------------------------------------------- files

    /// Destination of imports started from the currently shown Project panel view.
    pub fn import_bin(&self) -> filmcraft_project::BinId {
        panels::project::import_bin(self)
    }

    pub fn file_dialog(&mut self, ctx: &egui::Context, id: &str, params: &Value) -> Result<Value, String> {
        match id {
            "file.import" => {
                let exts: Vec<&str> = filmcraft_media::VIDEO_EXTENSIONS
                    .iter()
                    .chain(filmcraft_media::AUDIO_EXTENSIONS)
                    .chain(filmcraft_media::STILL_EXTENSIONS)
                    .chain(&["srt", "vtt", "scc", "edl", "xml", "fcpxml", "otio", "aaf", "omf", "prfpset", "fcproj"])
                    .copied()
                    .collect();
                let bin = params.get("bin").cloned();
                // a system without the FilmCraft type can still show projects for import
                let request = PickRequest::open_many("import").filter(tl!("Media"), &exts).filter(tl!("All files"), &["*"]).by_reference();
                self.pick(request, move |app, picked| import_picked(app, picked, bin))
            }
            // File ▸ Import with Image Sequence: choose the first numbered still
            "file.importImageSequence" => {
                let request = PickRequest::open("import").filter(tl!("Media"), filmcraft_media::STILL_EXTENSIONS);
                self.pick(request, |app, picked| run_on_first(app, &picked, "file.importImageSequence"))
            }
            "file.saveAs" | "file.save" | "file.saveCopy" => {
                let suggested =
                    if id == "file.saveCopy" { format!("{} copy.fcproj", self.session.project.name) } else { format!("{}.fcproj", self.session.project.name) };
                let cmd = if id == "file.saveCopy" { "file.saveCopy" } else { "file.saveAs" };
                let request =
                    PickRequest::save("project").filter(tl!("FilmCraft Project"), &["fcproj"]).file_name(suggested).suggested_extension("fcproj").save_as(true);
                self.pick(request, move |app, picked| {
                    let Some(path) = picked_paths(&picked).into_iter().next() else { return };
                    let r = app.session.execute(cmd, json!({"path": path})).map_err(|e| e.to_string());
                    match &r {
                        Ok(_) => crate::menus::saved_status(app, cmd, &path),
                        Err(e) => app.ui.status = e.clone(),
                    }
                    report(app, r);
                })
            }
            "file.open" => {
                // where the system's type database lacks `.fcproj`, "All files" keeps saved projects reachable
                let request = PickRequest::open("project").filter(tl!("FilmCraft Project"), &["fcproj"]).filter(tl!("All files"), &["*"]);
                let ctx = ctx.clone();
                self.pick(request, move |app, picked| {
                    let Some(path) = picked_paths(&picked).into_iter().next() else { return };
                    let r = match panels::save_prompts::ask_before_open(app, &ctx, &path, false) {
                        Some(asked) => asked,
                        None => app.session.execute("file.open", json!({"path": path})).map_err(|e| e.to_string()),
                    };
                    report(app, r);
                })
            }
            "graphics.newFromFile" => {
                let exts: Vec<&str> = filmcraft_media::STILL_EXTENSIONS.iter().chain(filmcraft_media::VIDEO_EXTENSIONS).copied().collect();
                let request = PickRequest::open("import").filter(tl!("Media"), &exts);
                self.pick(request, |app, picked| run_on_first(app, &picked, "graphics.newFromFile"))
            }
            "captions.import" => {
                let request = PickRequest::open("captions").filter(tl!("Captions"), &["srt", "vtt", "scc", "mcc", "stl", "ttml", "dfxp", "xml"]);
                self.pick(request, |app, picked| run_on_first(app, &picked, "captions.import"))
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
        // The browser's save panel takes bytes, not a path: the export is written where the web host downloads it.
        if let Some(path) = crate::native_dialogs::browser_export_path(ctx, &format!("{stem}.{ext}")) {
            return export_to(self, &id, p, path);
        }
        self.pick(request, move |app, picked| {
            let Some(path) = picked_paths(&picked).into_iter().next() else { return };
            let _ = export_to(app, &id, p, path);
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

#[cfg(test)]
mod tests {
    use craft::host::{FileHandle, Picked, Wake};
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
        super::import_picked(&mut app, Picked::Handles(vec![handle]), Some(json!(bin)));
        assert_eq!(app.take_pending_import(8), None, "a dropped file is no pick");
        assert_eq!(app.take_pending_import(7), Some(filmcraft_project::BinId(bin)));
        assert_eq!(app.take_pending_import(7), None, "taken once");
    }
}
