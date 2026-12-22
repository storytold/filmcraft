use craft::platform::open::{Intake, same_file};
use craft::ui::runtime::windows::{WindowAction, WindowHost};
use filmcraft_engine::project::ItemId;

use super::{FilmcraftApp, PanelKind, json, panels, state::Mode};

impl FilmcraftApp {
    /// Act on what the OS asked of the app since the last pass: files to open (a Finder double-click, Open With, a drop
    /// on the Dock icon) and Quit (from the Dock, or logging out), which asks about unsaved changes as Cmd+Q does.
    pub(super) fn logic_os_requests(&mut self, ctx: &egui::Context) {
        // an open file dialog answers for the project it was opened over: what the OS asks waits for it
        if self.pending_pick() {
            return;
        }
        let Some(requests) = self.os_requests.as_ref().map(|intake| intake.take()) else { return };
        let windows = WindowHost::of(ctx);
        // A frame can run this more than once, and only the first run sees what came: the frame tells the others.
        let frame = ctx.cumulative_frame_nr();
        if ctx.input(|i| i.viewport().close_requested()) {
            self.quit_frame = self.quit_frame.max(Some(frame));
        }
        for request in requests {
            match request {
                // a window that takes control input only takes no files from outside either
                Intake::Open(_) if self.control_input_only => {}
                Intake::Open(paths) => {
                    // bring the window forward: another app asked
                    if ctx.input(|i| i.viewport().minimized) == Some(true) {
                        windows.act(egui::ViewportId::ROOT, WindowAction::Restore);
                    }
                    windows.act(egui::ViewportId::ROOT, WindowAction::Focus);
                    self.os_files.push_back(paths);
                }
                Intake::Quit => {
                    windows.act(egui::ViewportId::ROOT, WindowAction::Close);
                    self.quit_frame = Some(frame + 1); // the window's close request comes with the next frame
                }
                // nothing feeds these to the desktop app: its drops go to `handle_drops`
                Intake::Dropped { .. } | Intake::OpenFor { .. } | Intake::Bytes { .. } => {}
            }
        }
        // A new save prompt replaces the one that is open, and what that one was for: files wait for its answer, and
        // for the one Quit asks for. An app that is quitting opens none.
        let quitting = self.quit_confirmed || self.quit_frame.is_some_and(|last| frame <= last);
        if quitting && !self.os_files.is_empty() {
            ctx.request_repaint(); // they open once it's over, if the app stays
        }
        while !quitting
            && self.save_prompt.is_none()
            && let Some(paths) = self.os_files.pop_front()
        {
            self.open_from_os(ctx, &paths);
        }
    }

    /// Open the first project in `paths` as Home's Recent list does, and import the media beside it. A project that
    /// can't be opened leaves the open one as it was, with nothing imported.
    fn open_from_os(&mut self, ctx: &egui::Context, paths: &[std::path::PathBuf]) {
        let (projects, media): (Vec<String>, Vec<String>) =
            paths.iter().map(|path| path.to_string_lossy().into_owned()).partition(|path| is_project_file(path));
        // the project that is open shows as it stands, not as its file last saved it
        let other = projects.first().filter(|path| !self.is_open(path));
        if let Some(path) = other {
            if panels::save_prompts::ask_before_open(self, ctx, path, true, media.clone()).is_some() {
                return;
            }
            if let Err(e) = crate::menus::invoke(self, ctx, "file.open", json!({"path": path})) {
                self.status(e);
                return;
            }
        }
        let items = if media.is_empty() { Vec::new() } else { self.import_paths(ctx, media) };
        // opened, not dropped: into a project with no sequence yet they go onto one, as at launch, and the Timeline
        // takes the keys, so the step keys reach the clip before anything is clicked
        match self.session.open_on_sequence(&items) {
            Ok(Some(_)) => self.focus_panel(PanelKind::Timeline),
            Ok(None) => {}
            Err(e) => self.status(e.to_string()),
        }
        let imported = !items.is_empty();
        if other.is_some() || self.ui.mode == Mode::Home && (!projects.is_empty() || imported) {
            self.ui.mode = Mode::Edit;
        }
    }

    /// Whether the project at `path` is the one open.
    fn is_open(&self, path: &str) -> bool {
        let path = std::path::Path::new(path);
        self.session.path.as_deref().is_some_and(|open| same_file(std::path::Path::new(open), path, std::fs::canonicalize(path).ok().as_deref()))
    }

    /// Import the files the window took: those the dock's windows and the window's drop veil
    /// reported last frame (`window_files`), which no panel's own target took. Files with a path
    /// import into the bin; into a project with no sequence yet, the clips among them go onto one,
    /// which takes the keys, as the clips a launch opens do (a drop on the Program monitor is a way
    /// to see the clip, and the empty Timeline's own target makes a sequence of a drop on it). A
    /// by-reference page drop (a handle, no path and no bytes) goes to the window intake as a
    /// dropped file, and the platform resolves the handle there.
    pub(super) fn handle_drops(&mut self, ctx: &egui::Context) {
        let (by_reference, with_path): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.window_files).into_iter().partition(|file| file.path.is_none() && file.bytes.is_none() && file.handle.is_some());
        let paths: Vec<String> = with_path.into_iter().filter_map(|file| file.path).map(|path| path.to_string_lossy().to_string()).collect();
        if !paths.is_empty() {
            let items = self.import_paths(ctx, paths);
            match self.session.open_on_sequence(&items) {
                Ok(Some(_)) => self.focus_panel(PanelKind::Timeline),
                Ok(None) => {}
                Err(e) => self.status(e.to_string()),
            }
        }
        if let Some(intake) = &self.intake {
            intake.dropped(
                by_reference
                    .into_iter()
                    .map(|file| craft::platform::open::DroppedFile { path: None, name: file.name, bytes: None, handle: file.handle })
                    .collect(),
            );
        }
    }

    /// Import the files and folders at `paths` that exist (a folder as a bin of its media, each
    /// sub-folder a bin within it, as in Premiere) and return the items made. A project file
    /// opens instead, as File ▸ Open would (asking first about unsaved changes, #3843), and makes
    /// no items.
    pub(crate) fn import_paths(&mut self, ctx: &egui::Context, paths: Vec<String>) -> Vec<ItemId> {
        // a project opened since the last pass shows its top
        self.ui.project_panel.sync_project(&self.session.project_instance);
        let bin = self.import_bin();
        let paths: Vec<String> = paths.into_iter().filter(|p| std::path::Path::new(p).exists()).collect();
        if let Some(project) = paths.iter().find(|p| is_project_file(p)) {
            // one project is open at a time: the rest of the drop is not imported into either
            let _ = crate::menus::invoke(self, ctx, "file.open", json!({"path": project}));
            return Vec::new();
        }
        if paths.is_empty() {
            return Vec::new();
        }
        // A dropped folder becomes a bin named after it, with its sub-folders as bins inside it
        // (Premiere's behaviour): `mediaBrowser.import` walks it with the Media Browser's depth and
        // folder budgets. Plain files import exactly as before: `imageSequence: false` keeps
        // `file.import`'s single-file behaviour.
        let imported = self.session.execute("mediaBrowser.import", json!({"paths": paths, "bin": bin.0, "imageSequence": false}));
        // Say why a drop did not fully import (a folder without media, an unsupported file), as the
        // Import dialog does.
        match imported {
            Ok(v) => {
                if let Some(errs) = v["errors"].as_array().filter(|e| !e.is_empty()) {
                    self.ui.status = errs.iter().filter_map(|e| e.as_str()).collect::<Vec<_>>().join("; ");
                } else if let Some(presets) = v["presets"].as_array().filter(|p| !p.is_empty()) {
                    // dropped preset files land in the Presets bin: open it and say how many
                    if !self.ui.expanded_fx.iter().any(|k| k == "Presets") {
                        self.ui.expanded_fx.push("Presets".to_string());
                    }
                    self.ui.status = tlf!("Imported {n} preset(s)", n = presets.len());
                }
                v["items"].as_array().map(|a| a.iter().filter_map(|i| i.as_u64()).map(ItemId).collect()).unwrap_or_default()
            }
            Err(e) => {
                self.ui.status = e.to_string();
                Vec::new()
            }
        }
    }
}

/// Whether a dropped file is a FilmCraft project (opened, not imported).
fn is_project_file(path: &str) -> bool {
    std::path::Path::new(path).extension().is_some_and(|e| e.eq_ignore_ascii_case("fcproj"))
}
