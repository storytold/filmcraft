//! Files dropped from the OS onto the Timeline. With Preferences ▸ Timeline ▸ "Place files dropped
//! onto the Timeline directly on the Timeline" (`drop_import_to_timeline`) they are also placed at
//! the pointer; with it off they are only imported to the bin.

use std::path::{Path, PathBuf};

use filmcraft_engine::Session;
use serde_json::json;

use crate::support::{Drive, Launch, builder, demo_session, egui_rect};

crate::support::driver!(Driver);

impl Driver {
    /// The demo project with a new 720p sequence open.
    fn new_sequence() -> Self {
        let mut s = demo_session();
        s.execute("file.newSequence", json!({"name":"Drop test","width":1280,"height":720,"fps":24})).unwrap();
        Self::open(s, builder())
    }

    /// An empty project: no sequence yet. Dropping on the empty Timeline must import *and* make a sequence.
    fn empty() -> Self {
        Self::open(Session::default(), builder())
    }

    fn pointer_to(&mut self, pos: egui::Pos2) {
        self.harness.input_mut().events.push(egui::Event::PointerMoved(pos));
        self.frames(1);
    }

    fn control_rect(&mut self, id: &str) -> egui::Rect {
        egui_rect(self.expect_rect(id))
    }

    /// A point 60 px into the Timeline's clip area on the named track row, in the part of the row the
    /// ruler does not cover: in a short Timeline body the first rows can scroll partly under it.
    fn point_on_row(&mut self, row_control: &str) -> egui::Pos2 {
        let row = self.control_rect(row_control);
        let panel = self.control_rect("panel.Timeline");
        let top = self.element_rect("timeline.ruler").map_or(row.min.y, |ruler| row.min.y.max((ruler[1] + ruler[3]) as f32));
        egui::pos2(panel.min.x + self.app().ui.timeline.header_w + 60.0, (top + row.max.y) / 2.0)
    }

    /// Drops `paths` with the pointer at `at`, as the OS does: the pointer is hovering first, then one
    /// frame carries the dropped files. They are cleared afterwards, as egui only reports them once.
    fn drop_files(&mut self, at: egui::Pos2, paths: &[PathBuf]) {
        self.pointer_to(at);
        for path in paths {
            self.harness.input_mut().dropped_files.push(std::sync::Arc::new(OsFile(path.clone())));
        }
        self.frames(1);
        self.harness.input_mut().dropped_files.clear();
        self.frames(1);
    }

    fn drop_on_row(&mut self, row_control: &str, path: &Path) {
        let at = self.point_on_row(row_control);
        self.drop_files(at, &[path.to_path_buf()]);
    }

    fn drop_on_empty_timeline(&mut self, path: &Path) {
        let at = self.control_rect("panel.Timeline").center();
        self.drop_files(at, &[path.to_path_buf()]);
    }

    /// (video clips, audio clips) on the active sequence.
    fn clip_counts(&mut self) -> (usize, usize) {
        let q = self.app().session.active_sequence().unwrap();
        (q.video_tracks.iter().map(|t| t.items.len()).sum(), q.audio_tracks.iter().map(|t| t.items.len()).sum())
    }

    fn status(&mut self) -> String {
        self.app().ui.status.clone()
    }
}

/// A file the OS dropped on the window, as the native integration hands it to egui.
#[derive(Debug)]
struct OsFile(PathBuf);

impl egui::DroppedFile for OsFile {
    fn path(&self) -> &Path {
        &self.0
    }

    fn bytes(&self) -> Result<Vec<u8>, String> {
        std::fs::read(&self.0).map_err(|e| e.to_string())
    }
}

fn fixture(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/fixtures/ui-egui");
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

/// A small generated PNG still.
fn still(name: &str) -> PathBuf {
    let p = fixture(name);
    image::RgbaImage::from_pixel(64, 36, image::Rgba([40, 140, 220, 255])).save(&p).unwrap();
    p
}

#[test]
fn still_dropped_on_empty_timeline_creates_a_sequence() {
    let mut d = Driver::empty();
    assert!(d.app().session.active_sequence().is_none());
    d.drop_on_empty_timeline(&still("drop_still_empty_timeline.png"));
    assert_eq!(d.app().session.project.items.len(), 2, "still plus the new sequence");
    let status = d.status();
    assert!(d.app().session.active_sequence().is_some(), "status: {status}");
    assert_eq!(d.clip_counts(), (1, 0), "status: {status}");
}

#[test]
fn with_drop_import_off_the_file_is_only_imported() {
    let mut d = Driver::new_sequence();
    d.app().session.prefs.timeline.drop_import_to_timeline = false;
    let items_before = d.app().session.project.items.len();
    d.drop_on_row("timeline.track.V1.target", &still("drop_still_pref_off.png"));
    assert_eq!(d.app().session.project.items.len(), items_before + 1, "the still is imported to the bin");
    let status = d.status();
    assert_eq!(d.clip_counts(), (0, 0), "status: {status}");
}

/// Several files dropped at once land end to end, and one undo takes all of them off the Timeline.
#[test]
fn several_files_dropped_together_are_placed_in_one_undo_step() {
    let mut d = Driver::new_sequence();
    let at = d.point_on_row("timeline.track.V1.target");
    let files: Vec<PathBuf> = ["drop_many_a.png", "drop_many_b.png", "drop_many_c.png"].into_iter().map(still).collect();
    d.drop_files(at, &files);
    let status = d.status();
    assert_eq!(d.clip_counts(), (3, 0), "status: {status}");
    let spans: Vec<(i64, i64)> = {
        let q = d.app().session.active_sequence().unwrap();
        let mut v: Vec<_> = q.video_tracks.iter().flat_map(|t| t.items.iter()).map(|i| (i.start.0, i.end().0)).collect();
        v.sort();
        v
    };
    assert!(spans.windows(2).all(|w| w[0].1 == w[1].0), "end to end: {spans:?}");
    d.exec("edit.undo", json!({}));
    assert_eq!(d.clip_counts(), (0, 0), "one undo removes every placed clip");
}
