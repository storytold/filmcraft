//! File picks through the host `Files` service.
//!
//! A pick is asked for with [`FilmcraftApp::pick`] (menu and control commands) or
//! [`FilmcraftApp::pick_ui`] (a panel's Browse… / Import… / Export… button): what to show is a
//! `craft::host::PickRequest`, what to do with the answer is a continuation that takes the
//! [`Picked`]. Both only record the request in the app's one pending slot; the frame's first
//! step (`FilmcraftApp::poll_native_dialog`) submits it to the host's `Files`, which has the
//! context, and takes the answer on a later poll. The continuation therefore always runs at the
//! start of a frame, before the panels draw: a panel works on a copy of its state that it writes
//! back at the end of the frame, which would overwrite a value written in the middle of it.
//!
//! The continuation runs for every answer, `Cancelled` included, so a feature that keeps state for
//! its pick (a pending relink) can end it. A by-reference pick on the web that chose files answers
//! with their handles instead (`Files::take_handles`): they go to the handles continuation of
//! [`FilmcraftApp::pick_by_reference`], and a plain [`FilmcraftApp::pick`] leaves them unused. An `Unavailable` or `Failed` answer
//! also reaches the status line. Save extensions and the Replace question belong to the host's
//! file service (`ExtensionPolicy`, `ReplaceGuard`).
//!
//! Each kind of dialog ([`PickRequest::purpose`]) starts in the folder it was last used in, also after a restart
//! ([`saved_folders`], #7117), unless its request names a folder.
//!
//! One pick is pending at a time; asking for another one meanwhile is refused.
//! While a pick is open the app is modal ([`FilmcraftApp::dialog_holds_input`], #2018): the window system's input is
//! dropped, so nothing outside the dialog starts or changes work; Quit still quits.

#[cfg(not(target_arch = "wasm32"))]
use std::collections::HashMap;
#[cfg(not(target_arch = "wasm32"))]
use std::path::{Path, PathBuf};
use std::time::Duration;

use craft::host::{FileHandle, PickId, PickRequest, Picked};
#[cfg(not(target_arch = "wasm32"))]
use filmcraft_engine::autosave::Preferences;
use serde_json::{Value, json};

use crate::FilmcraftApp;

/// What to do with a pick's answer.
pub(crate) type Continuation = Box<dyn FnOnce(&mut FilmcraftApp, Picked) + Send>;

/// What to do with the browser-held files a by-reference pick chose.
pub(crate) type HandlesContinuation = Box<dyn FnOnce(&mut FilmcraftApp, Vec<FileHandle>) + Send>;

/// What the host's `Files` is asked: a pick, or a save of bytes the app already built (the
/// desktop asks for the path and writes them, the browser downloads them).
enum Submission {
    Pick(PickRequest),
    Save(PickRequest, Vec<u8>),
}

/// The pick the app waits for: its request until the host's `Files` has it, then its ticket.
pub(crate) struct PendingDialog {
    request: Option<Submission>,
    id: Option<PickId>,
    then: Continuation,
    handles: Option<HandlesContinuation>,
}

impl FilmcraftApp {
    /// Asks for `request` and calls `then` with the answer on a later frame. Answers
    /// `{"dialog": "open"}` while the pick is pending; a second pick is refused.
    pub fn pick(&mut self, request: PickRequest, then: impl FnOnce(&mut FilmcraftApp, Picked) + Send + 'static) -> Result<Value, String> {
        self.queue(Submission::Pick(request), Box::new(then))
    }

    /// [`Self::pick`] for a by-reference request: files the browser holds and has not read reach
    /// `handles`; every other answer reaches `then`.
    pub fn pick_by_reference(
        &mut self,
        request: PickRequest,
        then: impl FnOnce(&mut FilmcraftApp, Picked) + Send + 'static,
        handles: impl FnOnce(&mut FilmcraftApp, Vec<FileHandle>) + Send + 'static,
    ) -> Result<Value, String> {
        self.queue(Submission::Pick(request.by_reference()), Box::new(then))?;
        if let Some(pending) = self.native_dialog.as_mut() {
            pending.handles = Some(Box::new(handles));
        }
        Ok(json!({"dialog": "open"}))
    }

    /// [`Self::pick`] for a save: `bytes` go to the file the user chooses (or the browser's
    /// download), so a menu export builds its content before it asks where to put it.
    pub fn save_bytes(&mut self, request: PickRequest, bytes: Vec<u8>, then: impl FnOnce(&mut FilmcraftApp, Picked) + Send + 'static) -> Result<Value, String> {
        self.queue(Submission::Save(request, bytes), Box::new(then))
    }

    /// Records `submission` in the one pending slot; a second one is refused.
    fn queue(&mut self, submission: Submission, then: Continuation) -> Result<Value, String> {
        if self.pending_pick() {
            return Err(tl!("A file dialog is already open").into());
        }
        self.native_dialog = Some(PendingDialog { request: Some(submission), id: None, then, handles: None });
        Ok(json!({"dialog": "open"}))
    }

    /// [`Self::pick`] for a panel's button: a refusal (another pick is pending) goes to the status line.
    pub fn pick_ui(&mut self, request: PickRequest, then: impl FnOnce(&mut FilmcraftApp, Picked) + Send + 'static) {
        if let Err(e) = self.pick(request, then) {
            self.ui.status = e;
        }
    }

    /// Whether a pick is waiting for its answer.
    pub fn pending_pick(&self) -> bool {
        self.native_dialog.is_some()
    }

    /// Whether a file dialog is open; the same fact as [`Self::pending_pick`].
    pub fn native_dialog_open(&self) -> bool {
        self.pending_pick()
    }

    /// Whether an open file dialog holds the app modal (#2018): the runtime drops the window system's input
    /// (`WindowInput::Dropped`, as under `--control-input-only`), so clicks, keys, drops onto any window and native-menu
    /// commands other than Quit do nothing while it is up. A close request still runs the close path, so Quit works,
    /// and the save prompt it opens takes input again, or Quit could not be answered. Agents keep working: injected
    /// input and the control channel are untouched. Not on the web: a browser's file chooser may never report a
    /// cancel, and a page whose input waits for that answer could not be used again.
    pub(crate) fn dialog_holds_input(&self) -> bool {
        cfg!(not(target_arch = "wasm32")) && self.native_dialog_open() && self.save_prompt.is_none()
    }

    /// Shows the native panels the host's `Files` was asked for and settles their answers, once per pass after the UI
    /// (craft-dialogs' `FilePanels::pump_with`), over the main window, which is the panels' parent. The Replace question
    /// and the in-app chooser a pick falls back to open on the main window's dialog host. Without this nothing reads
    /// the requests the service queued, and a pick waits for its answer for ever.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn pump_file_panels(&mut self, ctx: &egui::Context, frame: &eframe::Frame) {
        let Some(panels) = self.file_panels.as_mut() else { return };
        crate::panels::dialogs::host(ctx).with(|dialogs| panels.pump_with(dialogs, Some(frame)));
        self.save_dialog_folders();
    }

    /// Saves the folders the file dialogs were used in since the last save, for the next start ([`saved_folders`]).
    /// The others stay as the preferences have them, so a reset of the preferences forgets them.
    #[cfg(not(target_arch = "wasm32"))]
    fn save_dialog_folders(&mut self) {
        let Some(service) = &self.file_service else { return };
        let folders = service.last_folders();
        if folders == self.saved_dialog_folders {
            return;
        }
        let chosen = folders.iter().filter(|(purpose, folder)| self.saved_dialog_folders.get(*purpose) != Some(*folder));
        let chosen: Vec<_> = chosen.filter_map(|(purpose, folder)| Some((purpose.clone(), folder.to_str()?.to_owned()))).collect();
        self.saved_dialog_folders = folders;
        let mut prefs = self.session.prefs.clone();
        prefs.dialog_folders.extend(chosen);
        if prefs == self.session.prefs {
            return;
        }
        if let Err(e) = self.session.set_prefs(prefs) {
            log::warn!("the folders of the file dialogs could not be saved: {e}");
        }
    }

    /// Submits a queued request to the host's `Files` and runs the continuation once the answer is
    /// there (called first thing every frame). While the pick is open the frame loop polls at a low rate.
    pub(crate) fn poll_native_dialog(&mut self, ctx: &egui::Context) {
        let Some(pending) = self.native_dialog.as_mut() else { return };
        let Some(host) = craft::host::Host::try_of_ctx(ctx) else {
            return self.finish_pick(ctx, Picked::Unavailable(tl!("No file service is available").into()));
        };
        let files = host.files();
        if let Some(submission) = pending.request.take() {
            pending.id = Some(match submission {
                Submission::Pick(request) => files.pick(request),
                Submission::Save(request, bytes) => files.save(request, bytes),
            });
        }
        let Some(id) = pending.id else { return };
        if let Some(handles) = files.take_handles(id) {
            if let Some(then) = self.native_dialog.take().and_then(|pending| pending.handles) {
                then(self, handles);
            }
            ctx.request_repaint();
            return;
        }
        let Some(picked) = files.take_answer(id) else {
            ctx.request_repaint_after(Duration::from_millis(100));
            return;
        };
        self.finish_pick(ctx, picked);
    }

    /// Ends the pending pick with `picked`: a failure reaches the status line, the continuation runs.
    fn finish_pick(&mut self, ctx: &egui::Context, picked: Picked) {
        let Some(pending) = self.native_dialog.take() else { return };
        if let Picked::Unavailable(why) | Picked::Failed(why) = &picked {
            self.ui.status = why.clone();
        }
        (pending.then)(self, picked);
        ctx.request_repaint();
    }
}

/// The folder each kind of file dialog was last used in, from the preferences in `data_dir`: what the file service
/// starts with.
#[cfg(not(target_arch = "wasm32"))]
pub fn saved_folders(data_dir: &Path) -> HashMap<String, PathBuf> {
    let prefs = Preferences::load(&data_dir.join("preferences.json"));
    prefs.dialog_folders.into_iter().map(|(purpose, folder)| (purpose, folder.into())).collect()
}

/// Where an export named `file_name` goes on a host that saves only through the browser (it picks no paths, and its
/// save panel takes bytes, not a path to write): a file under `/exports`, which the web host offers as a download or
/// hands to the page that embeds the app. `None` where a save panel answers a path.
pub(crate) fn browser_export_path(ctx: &egui::Context, file_name: &str) -> Option<String> {
    let host = craft::host::Host::try_of_ctx(ctx)?;
    let files = host.files();
    (!files.can_pick() && files.browser_saves()).then(|| format!("/exports/{file_name}"))
}

/// A save dialog's suggested `name` may be a full path (Quick Export's): the basename is the suggested file name and,
/// when the parent is an absolute folder that exists, the dialog starts there (#2018). A folder (`/tmp/`), a root or
/// an empty name has no file name to suggest and is kept as typed; a relative parent would resolve against the app's
/// working folder, not the user's, so it is left out.
pub(crate) fn save_name_parts(name: &str) -> (Option<std::path::PathBuf>, String) {
    let path = std::path::Path::new(name);
    let Some(file) = path.file_name().filter(|_| !name.ends_with(std::path::MAIN_SEPARATOR)) else { return (None, name.to_string()) };
    let dir = path.parent().filter(|dir| dir.is_absolute() && dir.is_dir()).map(std::path::Path::to_path_buf);
    (dir, file.to_string_lossy().into_owned())
}

/// `request` suggesting `name`, split by [`save_name_parts`].
fn suggest_save_name(request: PickRequest, name: &str) -> PickRequest {
    let (dir, file) = save_name_parts(name);
    let request = request.file_name(file);
    match dir {
        Some(dir) => request.directory(dir),
        None => request,
    }
}

/// Export entries that run from the menus through the save panel: command, filter label,
/// extension.
pub(crate) const EXPORT_SAVE_DIALOGS: [(&str, &str, &str); 7] = [
    ("markers.exportCsv", "Marker report (CSV)", "csv"),
    ("file.exportEdl", "EDL", "edl"),
    ("file.exportFcp7Xml", "Final Cut Pro XML", "xml"),
    ("file.exportFcpxml", "FCPXML", "fcpxml"),
    ("file.exportOtio", "OpenTimelineIO", "otio"),
    ("file.exportAle", "Avid Log Exchange", "ale"),
    ("file.exportSelectionProject", "FilmCraft Project", "fcproj"),
];

/// A native file dialog. Filters are a name and extensions without dots.
// Kept for readers not yet migrated: native_dialogs::FileDialog; remove when they migrate
#[derive(Clone, Debug)]
pub enum FileDialog {
    /// Choose one or more files (File ▸ Import; one file where only the first is used).
    OpenFiles { exts: Vec<String> },
    /// Choose one file.
    OpenFile { filter: String, exts: Vec<String> },
    /// Choose a FilmCraft project to open.
    OpenProject,
    /// Save a FilmCraft project, suggesting `name`.
    SaveProject { name: String },
    /// Save a file, suggesting `name`.
    SaveAs { filter: String, exts: Vec<String>, name: String, adds_ext: bool },
    /// Choose a folder, starting at `at` when there is one.
    Folder { at: Option<String> },
    /// Choose one file to relink to (Link Media ▸ Locate…, Attach Proxies, Reconnect Full
    /// Resolution): the host's relink picker, which may take over the command (the web).
    Relink { exts: Vec<String>, hint: crate::RelinkHint },
}

// Kept for readers not yet migrated: native_dialogs::FileDialog; remove when they migrate
fn strings(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| (*s).to_string()).collect()
}

// Kept for readers not yet migrated: native_dialogs::FileDialog; remove when they migrate
impl FileDialog {
    pub fn open_files(exts: &[&str]) -> Self {
        Self::OpenFiles { exts: strings(exts) }
    }
    pub fn open_file(filter: &str, exts: &[&str]) -> Self {
        Self::OpenFile { filter: filter.to_string(), exts: strings(exts) }
    }
    pub fn save_as(filter: &str, exts: &[&str], name: &str) -> Self {
        Self::SaveAs { filter: filter.to_string(), exts: strings(exts), name: name.to_string(), adds_ext: true }
    }

    /// Like [`save_as`](Self::save_as), but the answer keeps the name as chosen: the caller picks
    /// the format from the extension and asks before replacing a file itself.
    pub fn save_as_named(filter: &str, exts: &[&str], name: &str) -> Self {
        Self::SaveAs { filter: filter.to_string(), exts: strings(exts), name: name.to_string(), adds_ext: false }
    }

    /// Whether `hooks` can show this dialog at all (a host without the picker leaves it out).
    pub fn available(&self, hooks: &crate::HostHooks) -> bool {
        hooks.run_dialog.is_some()
            || match self {
                Self::OpenFiles { .. } => hooks.pick_files.is_some(),
                Self::OpenFile { .. } => hooks.pick_open_file.is_some(),
                Self::OpenProject => hooks.pick_open_project.is_some(),
                Self::SaveProject { .. } => hooks.pick_save.is_some(),
                Self::SaveAs { .. } => hooks.pick_save_as.is_some(),
                Self::Folder { at } => hooks.pick_folder.is_some() || (at.is_some() && hooks.pick_folder_at.is_some()),
                Self::Relink { .. } => hooks.pick_file_for_relink.is_some() || hooks.pick_files.is_some(),
            }
    }
}

// Kept for the FileDialog readers until they move to PickRequest.
impl FileDialog {
    /// The host request that shows this dialog.
    fn request(self) -> PickRequest {
        fn with_filter(request: PickRequest, name: &str, exts: &[String]) -> PickRequest {
            let exts: Vec<&str> = exts.iter().map(String::as_str).collect();
            request.filter(name, &exts)
        }
        match self {
            Self::OpenFiles { exts } => {
                let request = with_filter(PickRequest::open_many("import"), tl!("Media"), &exts);
                // a system without the FilmCraft type can still show projects for import
                if exts.iter().any(|ext| ext == "fcproj") { request.filter(tl!("All files"), &["*"]) } else { request }
            }
            Self::OpenFile { filter, exts } => with_filter(PickRequest::open("import"), &filter, &exts),
            Self::OpenProject => PickRequest::open("project").filter(tl!("FilmCraft Project"), &["fcproj"]),
            Self::SaveProject { name } => {
                suggest_save_name(PickRequest::save("project").filter(tl!("FilmCraft Project"), &["fcproj"]), &name).suggested_extension("fcproj").save_as(true)
            }
            Self::SaveAs { filter, exts, name, adds_ext } => {
                let first = exts.iter().find(|e| !e.is_empty() && e.as_str() != "*").cloned();
                let request = suggest_save_name(with_filter(PickRequest::save("export"), &filter, &exts), &name);
                match first {
                    Some(ext) if adds_ext => request.suggested_extension(ext),
                    _ => request,
                }
            }
            Self::Folder { at } => match at.filter(|dir| !dir.is_empty()) {
                Some(dir) => PickRequest::folder("folder").directory(dir),
                None => PickRequest::folder("folder"),
            },
            Self::Relink { exts, .. } => with_filter(PickRequest::open("relink"), tl!("Media"), &exts),
        }
    }
}

// Kept for the FileDialog readers until they move to PickRequest.
/// The chosen paths of `picked` as text, the form the FileDialog continuations take.
fn path_strings(picked: &Picked) -> Vec<String> {
    picked.paths().iter().map(|p| p.to_string_lossy().into_owned()).collect()
}

// Kept for the FileDialog readers until they move to PickRequest.
impl FilmcraftApp {
    /// [`Self::pick`] for a [`FileDialog`]: `then` gets the chosen paths (none when cancelled), and
    /// an error it returns goes to the status line.
    pub fn pick_file_dialog(
        &mut self,
        dialog: FileDialog,
        then: impl FnOnce(&mut FilmcraftApp, Vec<String>) -> Result<Value, String> + Send + 'static,
    ) -> Result<Value, String> {
        self.pick(dialog.request(), move |app, picked| {
            if let Err(e) = then(app, path_strings(&picked)) {
                app.ui.status = e;
            }
        })
    }

    /// [`Self::pick_ui`] for a [`FileDialog`]: `then` gets the chosen paths (none when cancelled).
    pub fn pick_ui_file_dialog(&mut self, dialog: FileDialog, then: impl FnOnce(&mut FilmcraftApp, Vec<String>) + Send + 'static) {
        self.pick_ui(dialog.request(), move |app, picked| then(app, path_strings(&picked)));
    }
}

#[cfg(test)]
mod tests {
    use super::save_name_parts;

    /// The save dialogs' suggestion is split into the existing parent folder and the basename (#2018).
    #[test]
    fn save_name_splits_a_full_path_into_directory_and_basename() {
        let in_tmp = std::env::temp_dir().join("clip.mp4");
        let (dir, file) = save_name_parts(&in_tmp.to_string_lossy());
        assert_eq!(file, "clip.mp4");
        assert_eq!(dir.as_deref(), in_tmp.parent());
        // a parent that doesn't exist must not be suggested
        assert_eq!(save_name_parts("/no/such/dir/clip.mp4"), (None, "clip.mp4".to_string()));
        // a bare name stays as-is
        assert_eq!(save_name_parts("clip.mp4"), (None, "clip.mp4".to_string()));
        // a folder, a root, an empty name and a relative parent suggest no folder; the first three keep the text
        let tmp_dir = format!("{}{}", std::env::temp_dir().to_string_lossy().trim_end_matches(std::path::MAIN_SEPARATOR), std::path::MAIN_SEPARATOR);
        for name in [tmp_dir.as_str(), "/", ""] {
            assert_eq!(save_name_parts(name), (None, name.to_string()), "{name:?}");
        }
        assert_eq!(save_name_parts("src/clip.mp4"), (None, "clip.mp4".to_string()));
    }
}
