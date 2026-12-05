//! Lesson progress and the first-launch notice's "don't show again" flag (spec §7.8): stored in
//! their own file, `<data dir>/learn/progress.json` (browser localStorage key
//! `filmcraft.learn.progress` on the web), never in `preferences.json`.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

/// The localStorage key on the web build.
pub const STORAGE_KEY: &str = "filmcraft.learn.progress";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Progress {
    /// Lessons finished, by id.
    pub done: BTreeSet<String>,
    /// The lesson left part way and the step to resume at.
    pub current: Option<(String, usize)>,
    /// The first-launch notice's "Don't show again".
    pub first_run_dismissed: bool,
}

impl Progress {
    /// Read from text; anything that does not parse is the default (a corrupt file is not an error).
    pub fn parse(text: &str) -> Progress {
        serde_json::from_str(text).unwrap_or_default()
    }

    fn text(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default()
    }

    /// Progress from the app's data directory (localStorage on the web).
    pub fn load() -> Progress {
        #[cfg(target_arch = "wasm32")]
        {
            eframe::web::storage::local_storage_get(STORAGE_KEY).map(|t| Progress::parse(&t)).unwrap_or_default()
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            filmcraft_engine::autosave::default_data_dir().map(|d| Progress::load_in(&d)).unwrap_or_default()
        }
    }

    /// Write to the app's data directory (localStorage on the web). A failed write is logged.
    pub fn save(&self) {
        #[cfg(target_arch = "wasm32")]
        eframe::web::storage::local_storage_set(STORAGE_KEY, &self.text());
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(d) = filmcraft_engine::autosave::default_data_dir() {
            self.save_in(&d);
        }
    }

    /// `<data_dir>/learn/progress.json`.
    pub fn path_in(data_dir: &std::path::Path) -> std::path::PathBuf {
        data_dir.join("learn").join("progress.json")
    }

    /// Progress from `<data_dir>/learn/progress.json`; missing or corrupt reads as the default.
    pub fn load_in(data_dir: &std::path::Path) -> Progress {
        std::fs::read_to_string(Self::path_in(data_dir)).map(|t| Progress::parse(&t)).unwrap_or_default()
    }

    /// Write `<data_dir>/learn/progress.json`. A failed write is logged, not fatal.
    pub fn save_in(&self, data_dir: &std::path::Path) {
        let path = Self::path_in(data_dir);
        let r = path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|_| std::fs::write(&path, self.text()));
        if let Err(e) = r {
            log::warn!("saving lesson progress to {}: {e}", path.display());
        }
    }
}
