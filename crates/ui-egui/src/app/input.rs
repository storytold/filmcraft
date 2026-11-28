use filmcraft_engine::project::ItemId;

use super::{FilmcraftApp, json};

impl FilmcraftApp {
    /// Import the files the window took: those the dock's windows and the window's drop veil
    /// reported last frame (`window_files`), which no panel's own target took. Files with a path
    /// import into the bin; a by-reference page drop (a handle, no path and no bytes) goes to the
    /// window intake as a dropped file, and the platform resolves the handle there.
    pub(super) fn handle_drops(&mut self, ctx: &egui::Context) {
        let (by_reference, with_path): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.window_files).into_iter().partition(|file| file.path.is_none() && file.bytes.is_none() && file.handle.is_some());
        if !with_path.is_empty() {
            eprintln!(
                "DIAG a_native_timeline_project_drop_asks_before_replacing_a_dirty_project: handle_drops imports {:?}",
                with_path.iter().map(|f| f.path.clone()).collect::<Vec<_>>()
            );
        }
        let paths: Vec<String> = with_path.into_iter().filter_map(|file| file.path).map(|path| path.to_string_lossy().to_string()).collect();
        if !paths.is_empty() {
            self.import_paths(ctx, paths);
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
        let imported = self.session.execute("mediaBrowser.import", json!({"paths": paths, "bin": self.import_bin().0, "imageSequence": false}));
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
