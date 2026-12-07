//! Native file dialogs that don't stop the frame loop (#260).
//!
//! A dialog is asked for with [`FilmcraftApp::pick`]: what to show ([`FileDialog`]) and what to do
//! with the chosen paths. A host that can show dialogs without blocking ([`HostHooks::run_dialog`]:
//! the desktop app on Linux, where the XDG portal call would otherwise hold the UI thread until the
//! user chooses, and GNOME offers to force-quit the window after about five seconds) gets the
//! dialog and answers on a channel; the frame loop keeps running, and the continuation runs on the
//! frame the answer arrives (`FilmcraftApp::poll_native_dialog`). Without it the host's
//! synchronous pickers (`pick_files`, `pick_save_as`, …) are called and the continuation runs at
//! once, as before: headless tests, the control channel's stand-ins and other hosts are unchanged.
//!
//! Two entry points:
//! - [`FilmcraftApp::pick`] for menu and control-channel commands: with the synchronous pickers
//!   the continuation runs at once and its result is the command's (agents and tests see what
//!   they saw before); with the runner the command answers `{"dialog": "open"}`.
//! - [`FilmcraftApp::pick_ui`] for a panel's Browse… / Import… / Export… button: the continuation
//!   always runs at the start of a later frame, before the panels draw, since a panel works on a
//!   copy of its state that it writes back at the end of the frame. It writes into the dialog's
//!   stored state (`app.ui.…`, an egui temporary); when the user has closed that dialog meanwhile
//!   there is nothing to write into and the path is dropped.
//!
//! One dialog is open at a time; asking for another one meanwhile is refused. While a dialog is
//! open the app is modal (#2018): the window system's input is dropped (as in
//! `--control-input-only`), dock-panel drops and native-menu commands are refused, so nothing
//! outside the sheet starts or changes work. Quit still quits, as on macOS: a close request goes
//! through the normal flow. Agents keep working: the control channel and synthetic input are
//! untouched.
//!
//! A save dialog's answer always ends in one of the dialog's extensions: the first is added when
//! the chosen name has none of them ([`with_save_extension`]). GTK's file chooser, which the XDG
//! portal shows on GNOME and other GTK desktops, saves the name as typed, so `edit` would be
//! written without `.fcproj` and File ▸ Open's filter would hide it (#1644). When the name with
//! the extension added is a file that exists, the dialog's own replace prompt was about another
//! name, so the app asks before the continuation runs (automation ids `overwrite.replace`,
//! `overwrite.cancel`).

use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::Duration;

use serde_json::{Value, json};

use crate::{FilmcraftApp, HostHooks, RelinkHint};

/// A native file dialog. Filters are a name and extensions without dots.
#[derive(Clone, Debug)]
pub enum FileDialog {
    /// Choose one or more files (File ▸ Import; one file where only the first is used).
    OpenFiles { exts: Vec<String> },
    /// Choose one file.
    OpenFile { filter: String, exts: Vec<String> },
    /// Choose a FilmCraft project to open.
    OpenProject,
    /// Save a project, suggesting `name`. `default_ext` (`fcproj` or `prproj`) is the first Save-as-type filter and the extension added to a bare name; the other project type stays selectable.
    SaveProject { name: String, default_ext: String },
    /// Save a file, suggesting `name`.
    SaveAs { filter: String, exts: Vec<String>, name: String, adds_ext: bool },
    /// Choose a folder, starting at `at` when there is one.
    Folder { at: Option<String> },
    /// Choose one file to relink to (Link Media ▸ Locate…, Attach Proxies, Reconnect Full
    /// Resolution): the host's relink picker, which may take over the command (the web).
    Relink { exts: Vec<String>, hint: RelinkHint },
}

/// What to do with the chosen paths (none: cancelled). Its result is the request's (control
/// channel, menu) when the dialog answers at once; otherwise an error goes to the status line.
pub(crate) type Continuation = Box<dyn FnOnce(&mut FilmcraftApp, Vec<String>) -> Result<Value, String>>;

/// The dialog a host is showing, and what to do with its answer.
pub(crate) struct PendingDialog {
    answer: Receiver<Vec<String>>,
    then: Continuation,
}

/// A save dialog's answer that names an existing file once its extension was added: the
/// continuation waits for Replace (it then gets `path`) or Cancel (it gets nothing).
pub(crate) struct PendingOverwrite {
    pub(crate) path: String,
    then: Continuation,
}

/// `path` ending in one of `exts`, compared without case: as chosen when it already does, else
/// with the first added (`cut` → `cut.edl`, `a.filmcraft` → `a.filmcraft.fcproj`, `EDIT.FCPROJ`
/// stays). A trailing dot is dropped first (`cut.` → `cut.edl`).
pub fn with_save_extension(path: &str, exts: &[String]) -> String {
    let wanted: Vec<&str> = exts.iter().map(String::as_str).filter(|e| !e.is_empty() && *e != "*").collect();
    let Some(first) = wanted.first() else { return path.to_string() };
    let current = std::path::Path::new(path).extension().and_then(|e| e.to_str()).unwrap_or("");
    if wanted.iter().any(|e| e.eq_ignore_ascii_case(current)) {
        return path.to_string();
    }
    format!("{}.{first}", path.strip_suffix('.').unwrap_or(path))
}

fn strings(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| (*s).to_string()).collect()
}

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

    /// Save Project dialog for the live document: `default_ext` is `prproj` when that is the open format, else `fcproj`.
    pub fn save_project(name: impl Into<String>, default_ext: &str) -> Self {
        let default_ext = if default_ext.eq_ignore_ascii_case("prproj") { "prproj" } else { "fcproj" };
        Self::SaveProject { name: name.into(), default_ext: default_ext.to_string() }
    }

    /// The extensions a file saved through this dialog ends in (see [`with_save_extension`]);
    /// `None` for dialogs that don't save, or that accept any name.
    pub(crate) fn save_extensions(&self) -> Option<Vec<String>> {
        match self {
            // Preferred format first (bare names); the other stays accepted when the user switches type.
            Self::SaveProject { default_ext, .. } if default_ext.eq_ignore_ascii_case("prproj") => Some(vec!["prproj".to_string(), "fcproj".to_string()]),
            Self::SaveProject { .. } => Some(vec!["fcproj".to_string(), "prproj".to_string()]),
            Self::SaveAs { exts, adds_ext: true, .. } if exts.iter().any(|e| !e.is_empty() && e != "*") => Some(exts.clone()),
            _ => None,
        }
    }

    /// Whether `hooks` can show this dialog at all (a host without the picker leaves it out).
    pub fn available(&self, hooks: &HostHooks) -> bool {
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

    /// Show the dialog with the host's synchronous pickers, as before #260.
    fn run_now(self, hooks: &mut HostHooks) -> Vec<String> {
        let one = |p: Option<String>| p.into_iter().collect::<Vec<_>>();
        match self {
            Self::OpenFiles { exts } => hooks.pick_files.as_mut().map(|f| f(&refs(&exts))).unwrap_or_default(),
            Self::OpenFile { filter, exts } => one(hooks.pick_open_file.as_mut().and_then(|f| f(&filter, &refs(&exts)))),
            Self::OpenProject => one(hooks.pick_open_project.as_mut().and_then(|f| f())),
            Self::SaveProject { name, default_ext } => one(hooks.pick_save.as_mut().and_then(|f| f(&name, &default_ext))),
            Self::SaveAs { filter, exts, name, .. } => one(hooks.pick_save_as.as_mut().and_then(|f| f(&filter, &refs(&exts), &name))),
            Self::Folder { at } => one(match (at, hooks.pick_folder_at.as_mut()) {
                (Some(dir), Some(f)) => f(&dir),
                _ => hooks.pick_folder.as_mut().and_then(|f| f()),
            }),
            Self::Relink { exts, hint } => match hooks.pick_file_for_relink.as_mut() {
                Some(f) => one(f(&refs(&exts), Some(hint))),
                None => hooks.pick_files.as_mut().map(|f| f(&refs(&exts))).unwrap_or_default().into_iter().take(1).collect(),
            },
        }
    }
}

fn refs(v: &[String]) -> Vec<&str> {
    v.iter().map(String::as_str).collect()
}

impl FilmcraftApp {
    /// Show `dialog`, then call `then` with the chosen paths (empty when cancelled). With a host
    /// that shows dialogs without blocking, this returns `{"dialog": "open"}` and `then` runs on a
    /// later frame; otherwise `then` runs now and its result is returned. While a dialog is open
    /// another one is refused.
    pub fn pick(&mut self, dialog: FileDialog, then: impl FnOnce(&mut FilmcraftApp, Vec<String>) -> Result<Value, String> + 'static) -> Result<Value, String> {
        if self.dialog_busy() {
            return Err(tl!("A file dialog is already open").into());
        }
        let then = with_extension_check(&dialog, Box::new(then));
        if let Some(run) = self.hooks.run_dialog.as_mut() {
            self.native_dialog = Some(PendingDialog { answer: run(dialog), then });
            return Ok(json!({"dialog": "open"}));
        }
        let paths = dialog.run_now(&mut self.hooks);
        then(self, paths)
    }

    /// [`Self::pick`] for a panel's button: `then` returns nothing, and a refusal (another dialog is
    /// open) goes to the status line. `then` always runs at the start of a later frame, also with
    /// the host's synchronous pickers: a panel works on a copy of its state and writes it back at
    /// the end of the frame, which would overwrite a path written in the middle of it.
    pub fn pick_ui(&mut self, dialog: FileDialog, then: impl FnOnce(&mut FilmcraftApp, Vec<String>) + 'static) {
        if self.dialog_busy() {
            self.ui.status = tl!("A file dialog is already open").into();
            return;
        }
        let then: Continuation = Box::new(move |app, paths| {
            then(app, paths);
            Ok(Value::Null)
        });
        let then = with_extension_check(&dialog, then);
        let answer = match self.hooks.run_dialog.as_mut() {
            Some(run) => run(dialog),
            None => {
                let (tx, rx) = std::sync::mpsc::channel();
                // the receiver is alive (held here): sending can't fail
                let _ = tx.send(dialog.run_now(&mut self.hooks));
                rx
            }
        };
        self.native_dialog = Some(PendingDialog { answer, then });
    }

    /// Whether a file dialog is open (one the host shows without blocking).
    pub fn native_dialog_open(&self) -> bool {
        self.native_dialog.is_some()
    }

    /// A file dialog, or the replace prompt for its answer, is waiting for the user.
    fn dialog_busy(&self) -> bool {
        self.native_dialog.is_some() || self.overwrite_prompt.is_some()
    }

    /// The file the replace prompt asks about, if it is up.
    pub fn overwrite_prompt_path(&self) -> Option<&str> {
        self.overwrite_prompt.as_ref().map(|p| p.path.as_str())
    }

    /// Answer the replace prompt: Replace runs the continuation with the file, Cancel with
    /// nothing (as a cancelled dialog). An error goes to the status line.
    pub(crate) fn answer_overwrite(&mut self, replace: bool) {
        let Some(p) = self.overwrite_prompt.take() else { return };
        let paths = if replace { vec![p.path] } else { Vec::new() };
        if let Err(e) = (p.then)(self, paths) {
            self.ui.status = e;
        }
    }

    /// Run the open dialog's continuation once it has answered (called first thing every frame).
    /// While it is open the frame loop keeps polling at a low rate.
    pub(crate) fn poll_native_dialog(&mut self, ctx: &egui::Context) {
        let Some(pending) = &self.native_dialog else { return };
        let paths = match pending.answer.try_recv() {
            Ok(paths) => paths,
            Err(TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(100));
                return;
            }
            // the host's dialog ended without an answer (its thread failed): as if cancelled, but said
            Err(TryRecvError::Disconnected) => {
                self.ui.status = tl!("The file dialog could not be shown").into();
                Vec::new()
            }
        };
        let Some(pending) = self.native_dialog.take() else { return };
        if let Err(e) = (pending.then)(self, paths) {
            self.ui.status = e;
        }
        ctx.request_repaint();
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

/// `then` for `dialog`: a save dialog's answer gets its extension ([`with_save_extension`]), and
/// when that names an existing file other than the one chosen, the replace prompt holds `then`.
fn with_extension_check(dialog: &FileDialog, then: Continuation) -> Continuation {
    let Some(exts) = dialog.save_extensions() else { return then };
    Box::new(move |app, paths| {
        let Some(chosen) = paths.into_iter().next() else { return then(app, Vec::new()) };
        let path = with_save_extension(&chosen, &exts);
        if path != chosen && std::path::Path::new(&path).exists() {
            app.overwrite_prompt = Some(PendingOverwrite { path, then });
            return Ok(json!({"dialog": "replace"}));
        }
        then(app, vec![path])
    })
}

#[cfg(test)]
mod tests {
    use super::with_save_extension;

    fn exts(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn a_saved_name_gets_the_first_extension_unless_it_has_one_of_them() {
        let project = exts(&["fcproj", "prproj"]);
        assert_eq!(with_save_extension("/edits/cut", &project), "/edits/cut.fcproj");
        assert_eq!(with_save_extension("/edits/cut.", &project), "/edits/cut.fcproj");
        assert_eq!(with_save_extension("/edits/a.filmcraft", &project), "/edits/a.filmcraft.fcproj");
        assert_eq!(with_save_extension("/edits/v1.2 final", &project), "/edits/v1.2 final.fcproj");
        for kept in ["/edits/cut.fcproj", "/edits/CUT.FCPROJ", "/edits/Cut.FcProj", r"C:\Edits\cut.fcproj"] {
            assert_eq!(with_save_extension(kept, &project), kept);
        }
        // either project type is kept when the user switched Save-as-type
        assert_eq!(with_save_extension("/edits/cut.prproj", &project), "/edits/cut.prproj");
        let premiere = exts(&["prproj", "fcproj"]);
        assert_eq!(with_save_extension("/edits/cut", &premiere), "/edits/cut.prproj");
        assert_eq!(with_save_extension("/edits/cut.fcproj", &premiere), "/edits/cut.fcproj");
        // any of several extensions is kept; none gets the first
        let captions = exts(&["srt", "vtt", "scc"]);
        assert_eq!(with_save_extension("/c/subs.vtt", &captions), "/c/subs.vtt");
        assert_eq!(with_save_extension("/c/subs.txt", &captions), "/c/subs.txt.srt");
        // nothing to add: no extensions, or only a wildcard
        assert_eq!(with_save_extension("/c/any", &[]), "/c/any");
        assert_eq!(with_save_extension("/c/any", &exts(&["*", ""])), "/c/any");
        // never panics on odd input
        for odd in ["", ".", "/", "é.", "🦀", ".fcproj"] {
            let _ = with_save_extension(odd, &project);
        }
    }

    #[test]
    fn save_project_orders_extensions_by_the_open_format() {
        use super::FileDialog;
        let fc = FileDialog::save_project("cut.fcproj", "fcproj");
        assert_eq!(fc.save_extensions().as_deref(), Some(["fcproj".to_string(), "prproj".to_string()].as_slice()));
        let pr = FileDialog::save_project("cut.prproj", "prproj");
        assert_eq!(pr.save_extensions().as_deref(), Some(["prproj".to_string(), "fcproj".to_string()].as_slice()));
    }
}
