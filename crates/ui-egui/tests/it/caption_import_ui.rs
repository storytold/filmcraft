//! Headless UI tests of File ▸ Import ▸ Captions…: the host's open panel picks the file and
//! `captions.import` reads it; what the import skipped or changed is listed in a dialog. Caption
//! files brought in by File ▸ Import… or a drop list theirs in the same dialog. Driven by
//! automation id through the control channel.

use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::channel;

use crate::support::{Drive, builder, driver, save_snapshot, start, with_snapshots};
use craft::host::{Picked, ScriptedFiles, Wake};
use craft::platform::open::{FileIntake, IntakeSender};
use craft::window::system::NoWindows;
use filmcraft_engine::Session;
use filmcraft_ui_egui::{
    FilmcraftApp,
    framework::{self, HostServices},
};
use serde_json::json;

driver! {
    Driver { os: IntakeSender, files: Arc<ScriptedFiles> }
}

impl Driver {
    fn new(session: Session) -> Self {
        let (tx, rx) = channel();
        let files = Arc::new(ScriptedFiles::held());
        let host_files = files.clone();
        let (intake, os) = FileIntake::new(Wake::new(|| {}));
        let app = FilmcraftApp::new(session, &egui::Context::default()).with_control(rx).with_os_requests(Rc::new(intake));
        let harness = with_snapshots(builder()).build_eframe(move |cc| {
            framework::install_headless_with(&cc.egui_ctx, Arc::new(NoWindows), HostServices { files: host_files, ..HostServices::headless() });
            app
        });
        start(Driver { harness, tx, os, files })
    }

    /// File ▸ Import ▸ Captions…, answering the open panel with `path`.
    fn import(&mut self, path: &std::path::Path) {
        self.ok("ui.menu.invoke", json!({"id": "captions.import"}));
        self.frames(2);
        assert!(self.files.answer(Picked::Paths(vec![path.to_path_buf()])).is_some(), "the open panel was asked");
        self.frames(3);
    }

    /// The warnings the dialog lists, from the UI state it shows.
    fn warnings(&mut self) -> Vec<String> {
        let v = self.ok("ui.inspect", json!({}))["ui"]["caption_import_warnings"]["warnings"].clone();
        serde_json::from_value(v).unwrap_or_default()
    }

    /// The automation ids of the warnings dialog on screen.
    fn warning_ids(&mut self) -> Vec<String> {
        let v = self.ok("ui.elements", json!({"prefix": "captionImport.warnings"}));
        v.as_array().into_iter().flatten().filter_map(|e| e["id"].as_str()).map(str::to_string).collect()
    }

    /// File ▸ Import…, answering the open panel with `paths`.
    fn import_media(&mut self, paths: &[&std::path::Path]) {
        self.ok("ui.menu.invoke", json!({"id": "file.import"}));
        self.frames(2);
        assert!(self.files.answer(Picked::Paths(paths.iter().map(|p| p.to_path_buf()).collect())).is_some(), "the open panel was asked");
        self.frames(3);
    }

    /// Drops `path` on the window as the OS does: the pointer hovers over the Program picture first.
    fn drop_file(&mut self, path: &std::path::Path) {
        let [x, y, w, h] = self.element("program.picture").expect("the Program picture");
        self.harness.input_mut().events.push(egui::Event::PointerMoved(egui::pos2(x + w / 2.0, y + h / 2.0)));
        self.frames(1);
        self.harness.input_mut().dropped_files.push(Arc::new(OsFile(path.to_path_buf())));
        self.frames(2);
        self.harness.input_mut().dropped_files.clear();
        self.frames(3);
    }

    /// Close the warnings dialog, checking it was on screen.
    fn close_warnings(&mut self, what: &str) {
        let ids = self.warning_ids();
        assert!(ids.iter().any(|id| id == "captionImport.warnings.close"), "{what}: the dialog is on screen: {ids:?}");
        self.ok("ui.click", json!({"id": "captionImport.warnings.close"}));
        self.frames(3);
        assert!(self.warning_ids().is_empty() && self.warnings().is_empty(), "{what}: Close closes it");
    }

    fn tracks(&mut self) -> usize {
        self.app().session.active_sequence().map_or(0, |q| q.caption_tracks.len())
    }
}

/// An import that skips part of the file lists the import's warnings in a dialog until Close; an
/// import with nothing to report shows no dialog.
#[test]
fn caption_import_lists_what_it_skipped() {
    let dir = tempfile::tempdir().unwrap();
    // stray text between cues, and a cue that ends before it starts
    let talk = dir.path().join("talk.srt");
    std::fs::write(
        &talk,
        "1\n00:00:01,000 --> 00:00:02,000\nHello\n\nstray note\n\n2\n00:00:04,000 --> 00:00:03,000\nBackwards\n\n3\n00:00:05,000 --> 00:00:06,000\nLast\n",
    )
    .unwrap();
    let clean = dir.path().join("clean.srt");
    std::fs::write(&clean, "1\n00:00:01,000 --> 00:00:02,000\nHello\n").unwrap();
    let new = || {
        let mut s = Session::default();
        s.execute("file.newSequence", json!({"name": "Main Edit", "audio": 1, "video": 1})).unwrap();
        s
    };
    // what `captions.import` itself reports for the file
    let v = new().execute("captions.import", json!({"path": talk.to_string_lossy()})).unwrap();
    let expected: Vec<String> = serde_json::from_value(v["warnings"].clone()).unwrap();
    assert!(!expected.is_empty(), "the import skips part of the file: {v}");

    let mut d = Driver::new(new());
    d.import(&talk);
    assert_eq!(d.tracks(), 1, "the file was imported");
    save_snapshot(&mut d, 3, "caption-import-warnings.png");
    assert_eq!(d.warnings(), expected, "the dialog lists every warning of the import");
    let ids = d.warning_ids();
    assert!(ids.iter().any(|id| id == "captionImport.warnings.close"), "the dialog is on screen: {ids:?}");
    d.ok("ui.click", json!({"id": "captionImport.warnings.close"}));
    d.frames(3);
    assert!(d.warning_ids().is_empty() && d.warnings().is_empty(), "Close closes it");

    // a file read as it is: no dialog
    d.import(&clean);
    assert_eq!(d.tracks(), 2, "the second file was imported");
    assert!(d.warning_ids().is_empty() && d.warnings().is_empty(), "no warnings, no dialog");
}

/// A file the OS dropped on the window, as the native integration hands it to egui.
#[derive(Debug)]
struct OsFile(std::path::PathBuf);

impl egui::DroppedFile for OsFile {
    fn path(&self) -> &std::path::Path {
        &self.0
    }

    fn bytes(&self) -> Result<Vec<u8>, String> {
        std::fs::read(&self.0).map_err(|e| e.to_string())
    }
}

/// Caption files brought in by File ▸ Import… or a drop list what the reader skipped in the same
/// dialog as File ▸ Import ▸ Captions… (#5791): one file's warnings as they are, several files'
/// each after its file's name. A clean file shows no dialog.
#[test]
fn caption_files_imported_or_dropped_list_what_was_skipped() {
    let dir = tempfile::tempdir().unwrap();
    // stray text between cues, and a cue that ends before it starts
    let talk = dir.path().join("talk.srt");
    std::fs::write(&talk, "1\n00:00:01,000 --> 00:00:02,000\nHello\n\nstray note\n\n2\n00:00:04,000 --> 00:00:03,000\nBackwards\n").unwrap();
    let late = dir.path().join("late.srt");
    std::fs::write(&late, "1\n00:00:09,000 --> 00:00:08,000\nBackwards\n\n2\n00:00:10,000 --> 00:00:11,000\nLast\n").unwrap();
    let clean = dir.path().join("clean.srt");
    std::fs::write(&clean, "1\n00:00:01,000 --> 00:00:02,000\nHello\n").unwrap();
    let new = || {
        let mut s = Session::default();
        s.execute("file.newSequence", json!({"name": "Main Edit", "audio": 1, "video": 1})).unwrap();
        s
    };
    // what `captions.import` itself reports for each file
    let engine = |path: &std::path::Path| -> Vec<String> {
        let v = new().execute("captions.import", json!({"path": path.to_string_lossy()})).unwrap();
        serde_json::from_value(v["warnings"].clone()).unwrap()
    };
    let (talk_warnings, late_warnings) = (engine(&talk), engine(&late));
    assert!(!talk_warnings.is_empty() && !late_warnings.is_empty(), "both files lose something");

    let mut d = Driver::new(new());
    d.import_media(&[&talk]);
    assert_eq!(d.tracks(), 1, "File ▸ Import brought the captions in");
    save_snapshot(&mut d, 3, "caption-file-import-warnings.png");
    assert_eq!(d.warnings(), talk_warnings, "File ▸ Import lists the file's warnings");
    d.close_warnings("File ▸ Import");

    d.drop_file(&talk);
    assert_eq!(d.tracks(), 2, "the drop brought the captions in");
    assert_eq!(d.warnings(), talk_warnings, "a drop lists the file's warnings");
    d.close_warnings("drop");

    // two files at once: every warning of each, after its file's name
    d.import_media(&[&talk, &late]);
    let listed = d.warnings();
    assert_eq!(listed.len(), talk_warnings.len() + late_warnings.len(), "{listed:?}");
    for (name, warnings) in [("talk.srt", &talk_warnings), ("late.srt", &late_warnings)] {
        for w in warnings {
            assert!(listed.iter().any(|l| l.starts_with(name) && l.ends_with(w.as_str())), "{name}: {w} in {listed:?}");
        }
    }
    d.close_warnings("two files");

    // two files with the same name in different folders, skipping one cue and two: each file's
    // warnings after a name that tells it from the other
    let (a, b) = (dir.path().join("a"), dir.path().join("b"));
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    let (a_en, b_en) = (a.join("en.srt"), b.join("en.srt"));
    std::fs::write(&a_en, "1\n00:00:02,000 --> 00:00:01,000\nBackwards\n\n2\n00:00:03,000 --> 00:00:04,000\nKept\n").unwrap();
    std::fs::write(
        &b_en,
        "1\n00:00:02,000 --> 00:00:01,000\nBackwards\n\n2\n00:00:06,000 --> 00:00:05,000\nAlso backwards\n\n3\n00:00:07,000 --> 00:00:08,000\nKept\n",
    )
    .unwrap();
    let (a_warnings, b_warnings) = (engine(&a_en), engine(&b_en));
    assert!(!a_warnings.is_empty() && a_warnings.len() != b_warnings.len(), "different counts: {a_warnings:?} {b_warnings:?}");
    d.import_media(&[&a_en, &b_en]);
    let listed = d.warnings();
    let (a_name, b_name) = (std::path::Path::new("a").join("en.srt").display().to_string(), std::path::Path::new("b").join("en.srt").display().to_string());
    for (name, warnings) in [(&a_name, &a_warnings), (&b_name, &b_warnings)] {
        let own: Vec<&String> = listed.iter().filter(|l| l.starts_with(&format!("{name}: "))).collect();
        assert_eq!(own.len(), warnings.len(), "{name}: its own warnings, and no more, in {listed:?}");
        for w in warnings {
            assert!(own.iter().any(|l| l.ends_with(w.as_str())), "{name}: {w} in {listed:?}");
        }
    }
    d.close_warnings("two files with the same name");

    // the same name, but the other file is clean: the warnings still say which file they are about
    let c = dir.path().join("c");
    std::fs::create_dir_all(&c).unwrap();
    let c_en = c.join("en.srt");
    std::fs::write(&c_en, "1\n00:00:01,000 --> 00:00:02,000\nHello\n").unwrap();
    d.import_media(&[&a_en, &c_en]);
    let named: Vec<String> = a_warnings.iter().map(|w| format!("{a_name}: {w}")).collect();
    assert_eq!(d.warnings(), named, "a/en.srt's warnings, named apart from the clean c/en.srt");
    d.close_warnings("the same name, one file clean");

    // two OS opens with warnings, taken in one pass: the second batch's warnings join the first's
    d.os.open(vec![talk.clone()]);
    d.os.open(vec![late.clone()]);
    d.frames(3);
    let listed = d.warnings();
    let named: Vec<String> = talk_warnings.iter().map(|w| format!("talk.srt: {w}")).chain(late_warnings.iter().map(|w| format!("late.srt: {w}"))).collect();
    assert_eq!(listed, named, "both batches' warnings, each after its file's name");
    d.close_warnings("two batches");

    // a warned and a clean file of the same name, opened from the OS in one pass, in either order:
    // the warnings still say which en.srt they are about
    let a_named: Vec<String> = a_warnings.iter().map(|w| format!("{a_name}: {w}")).collect();
    for (first, second, order) in [(&a_en, &c_en, "warned first"), (&c_en, &a_en, "clean first")] {
        d.os.open(vec![first.clone()]);
        d.os.open(vec![second.clone()]);
        d.frames(3);
        assert_eq!(d.warnings(), a_named, "one pass, {order}");
        d.close_warnings(order);
    }

    // a clean file imported while the dialog is up joins it without a warning, and tells the names apart
    d.os.open(vec![a_en.clone()]);
    d.frames(3);
    assert_eq!(d.warnings(), a_warnings, "a/en.srt alone, as for one file");
    d.os.open(vec![c_en.clone()]);
    d.frames(3);
    assert_eq!(d.warnings(), a_named, "the clean c/en.srt came in while the dialog was up");
    d.close_warnings("clean file while the dialog is up");

    // clean files alone, in one pass, open nothing
    d.os.open(vec![clean.clone()]);
    d.os.open(vec![c_en.clone()]);
    d.frames(3);
    assert!(d.warning_ids().is_empty() && d.warnings().is_empty(), "clean files from the OS: no dialog");

    // a preset file's report sits in `documents` too, with warnings of its own: not caption ones
    let preset = dir.path().join("mixed.prfpset");
    std::fs::write(&preset, MIXED_PRESET).unwrap();
    let v = new().execute("file.import", json!({"paths": [preset.to_string_lossy()]})).unwrap();
    assert!(v["documents"][0]["warnings"].as_array().is_some_and(|w| !w.is_empty()), "the preset has warnings: {v}");
    d.import_media(&[&preset]);
    assert!(d.warning_ids().is_empty() && d.warnings().is_empty(), "a preset alone opens no caption dialog");
    d.import_media(&[&preset, &talk]);
    assert_eq!(d.warnings(), talk_warnings, "with a preset alongside, only the caption file's warnings, as for one file");
    d.close_warnings("preset and captions");

    // a file read as it is: no dialog, by either way in
    d.import_media(&[&clean]);
    d.drop_file(&clean);
    assert_eq!(d.tracks(), 21, "{} caption tracks", d.tracks());
    assert!(d.warning_ids().is_empty() && d.warnings().is_empty(), "no warnings, no dialog");
}

/// A preset file with one supported effect and one FilmCraft lacks, which the preset reader warns
/// about (the fixture of `mixed_supported_and_unsupported_preset_reports_warning` in the engine).
const MIXED_PRESET: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<PremiereData Version="3">
	<Tree ObjectID="1">
		<RootBin ObjectRef="2"/>
	</Tree>
	<BinTreeItem ObjectID="2">
		<Items Version="1">
			<Item Index="0" ObjectRef="3"/>
		</Items>
		<TreeItemBase Version="4">
			<Name>Root</Name>
		</TreeItemBase>
	</BinTreeItem>
	<TreeItem ObjectID="3">
		<TreeItemBase Version="4">
			<Name>Mixed Preset</Name>
			<Data ObjectRef="4"/>
		</TreeItemBase>
	</TreeItem>
	<FilterPresetItem ObjectID="4">
		<FilterPresets Version="1">
			<FilterPreset ObjectRef="5"/>
			<FilterPreset ObjectRef="7"/>
		</FilterPresets>
	</FilterPresetItem>
	<FilterPreset ObjectID="5">
		<FilterMatchName>ae.adbe black and white</FilterMatchName>
		<Component ObjectRef="6"/>
	</FilterPreset>
	<VideoFilterComponent ObjectID="6">
		<Component Version="6">
		</Component>
	</VideoFilterComponent>
	<FilterPreset ObjectID="7">
		<FilterMatchName>AE.ThirdParty.UnsupportedWarp</FilterMatchName>
		<Component ObjectRef="8"/>
	</FilterPreset>
	<VideoFilterComponent ObjectID="8">
		<Component Version="6">
		</Component>
	</VideoFilterComponent>
</PremiereData>"#;
