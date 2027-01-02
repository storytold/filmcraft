//! The card for a project copied beside other media of the same names.

use std::path::Path;

use crate::support::{Drive, builder, driver, launch, painted_texts, save_shot, start, with_shots};
use filmcraft_engine::Session;
use serde_json::json;

driver!(Driver);

const CARD: &str = "otherMedia.notice";

/// A tenth of a second of 8-bit mono sound at one level.
fn write_wav(path: &Path, level: u8) {
    let data = [level; 800];
    let mut wav = b"RIFF".to_vec();
    wav.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    for v in [1u16, 1] {
        wav.extend_from_slice(&v.to_le_bytes());
    }
    for v in [8000u32, 8000] {
        wav.extend_from_slice(&v.to_le_bytes());
    }
    for v in [1u16, 8] {
        wav.extend_from_slice(&v.to_le_bytes());
    }
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&(data.len() as u32).to_le_bytes());
    wav.extend_from_slice(&data);
    std::fs::write(path, wav).unwrap();
}

/// `film/cut.fcproj` with its sound, and `copy/cut.fcproj` beside another sound of that name.
fn projects() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    let (film, copy) = (root.path().join("film"), root.path().join("copy"));
    std::fs::create_dir_all(&film).unwrap();
    std::fs::create_dir_all(&copy).unwrap();
    write_wav(&film.join("C0001.wav"), 100);
    write_wav(&copy.join("C0001.wav"), 200);
    // another time than the first one's, which a copy would have
    let file = std::fs::File::options().write(true).open(copy.join("C0001.wav")).unwrap();
    file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000)).unwrap();
    let mut s = Session::default();
    s.execute("file.import", json!({"paths": [film.join("C0001.wav")]})).unwrap();
    s.execute("file.saveAs", json!({"path": film.join("cut.fcproj")})).unwrap();
    std::fs::copy(film.join("cut.fcproj"), copy.join("cut.fcproj")).unwrap();
    root
}

impl Driver {
    fn new() -> Self {
        let (harness, tx) = launch(Session::default(), with_shots(builder()));
        start(Driver { harness, tx })
    }

    fn open(&mut self, path: &Path) {
        self.exec("file.open", json!({"path": path}));
        while self.app().session.other_media.checking() {
            self.frames(1);
        }
        self.frames(3);
    }

    fn cards(&mut self) -> usize {
        let v = self.call("ui.elements", json!({"prefix": CARD}));
        v["result"].as_array().unwrap().iter().filter(|e| e["id"] == json!(CARD)).count()
    }
}

#[test]
fn the_card_stays_until_the_files_or_the_project_change() {
    let root = projects();
    let (film, copy) = (root.path().join("film/cut.fcproj"), root.path().join("copy/cut.fcproj"));
    let mut d = Driver::new();
    d.open(&film);
    assert_eq!(d.cards(), 0, "a project with its own media");
    d.open(&copy);
    assert_eq!(d.cards(), 1);
    assert!(painted_texts(&d.harness).iter().any(|t| t.galley.text().contains("C0001.wav") && t.galley.text().contains("Make Offline")));
    save_shot(&mut d, 5, "other_media_card.png");
    d.exec("prefs.set", json!({"key": "general.interfaceLanguage", "value": "de"}));
    d.frames(3);
    assert_eq!(d.cards(), 1, "one card, in the new language");
    d.exec("prefs.set", json!({"key": "general.interfaceLanguage", "value": "en"}));
    d.frames(3);
    // other messages leave it
    d.app().session.toast("Saved the thing");
    d.frames(3);
    assert_eq!(d.cards(), 1);
    d.open(&film);
    assert_eq!(d.cards(), 0, "another project");
    // no item uses the file any more; again with an undo
    d.open(&copy);
    assert_eq!(d.cards(), 1);
    let item = d.app().session.project.items.keys().next().unwrap().0;
    d.exec("media.makeOffline", json!({"items": [item]}));
    d.frames(3);
    assert_eq!(d.cards(), 0);
    d.exec("edit.undo", json!({}));
    d.frames(3);
    assert_eq!(d.cards(), 1);
    d.exec("file.save", json!({}));
    d.frames(3);
    assert_eq!(d.cards(), 1, "saved, which ends the check from the next open on");
}

#[test]
fn a_closed_card_stays_closed_for_the_project() {
    let root = projects();
    let copy = root.path().join("copy/cut.fcproj");
    let mut d = Driver::new();
    for _ in 0..2 {
        d.open(&copy);
        assert_eq!(d.cards(), 1, "also when it is opened again");
        d.click("otherMedia.notice.close");
        d.frames(3);
        assert_eq!(d.cards(), 0);
    }
    d.exec("file.newBin", json!({"name": "x"}));
    d.frames(3);
    assert_eq!(d.cards(), 0);
}
