//! Crash-recovery checkpoints.
use super::folder_session::trim;
use super::project_folder::current;
use filmcraft_format::project_folder::{Checkpoint, CheckpointStore, load_checkpoint};
use filmcraft_project::{ItemId, Project};
use std::path::{Path, PathBuf};
use std::{fs, io, io::Write, sync::Arc};
use tempfile::{TempDir, tempdir};

const CUT: ItemId = ItemId(73);

/// An editing session that notes its latest checkpoint in a file, as the app's journal would.
struct Editing {
    dir: TempDir,
    store: CheckpointStore,
    project: Arc<Project>,
}

impl Editing {
    fn new() -> Self {
        let dir = tempdir().unwrap();
        let project = filmcraft_format::decode(&serde_json::to_vec(&current()).unwrap()).unwrap().project;
        Self { store: CheckpointStore::new(dir.path()), dir, project: Arc::new(project) }
    }

    fn trim(&mut self, frame: i64) {
        trim(Arc::make_mut(&mut self.project), CUT, frame);
    }

    fn marker(&self) -> PathBuf {
        self.dir.path().join("marker.json")
    }

    fn checkpoint(&mut self) -> u64 {
        let marker = self.marker();
        self.store.write(&self.project, |c| note(&marker, c)).unwrap()
    }

    fn latest(&self) -> Checkpoint {
        serde_json::from_slice(&fs::read(self.marker()).unwrap()).unwrap()
    }

    /// The project as it's recovered after a crash now.
    fn recovered(&self) -> Project {
        load_checkpoint(self.dir.path(), &self.latest()).unwrap().project
    }

    fn files(&self) -> Vec<PathBuf> {
        files(self.dir.path())
    }

    fn size(&self) -> u64 {
        self.files().iter().map(|path| fs::metadata(path).unwrap().len()).sum()
    }
}

fn files(dir: &Path) -> Vec<PathBuf> {
    let paths = fs::read_dir(dir).unwrap().map(|entry| entry.unwrap().path());
    paths.filter(|path| path.file_name().unwrap().to_str().unwrap().starts_with("checkpoint-")).collect()
}

fn note(marker: &Path, checkpoint: &Checkpoint) -> io::Result<()> {
    filmcraft_format::atomic_write(marker, &serde_json::to_vec(checkpoint)?)
}

fn full(_: &Checkpoint) -> io::Result<()> {
    Err(io::ErrorKind::StorageFull.into())
}

#[test]
fn a_checkpoint_writes_what_changed_and_recovers_all_of_it() {
    let mut e = Editing::new();
    let whole = e.checkpoint();
    assert_eq!(e.recovered(), *e.project);
    let same = e.checkpoint();

    e.trim(42);
    let item = serde_json::to_vec(e.project.item(CUT).unwrap()).unwrap().len() as u64;
    let trimmed = e.checkpoint();
    assert!((item..item + same + 16).contains(&trimmed) && trimmed < whole, "{trimmed} of {whole}, for {item}");
    assert_eq!(e.recovered(), *e.project);

    // Bytes left by a write that failed go with the next one.
    let before = e.size();
    let mut file = fs::OpenOptions::new().append(true).open(&e.files()[0]).unwrap();
    file.write_all(&[7; 1 << 20]).unwrap();
    assert_eq!(e.checkpoint(), e.size() - before);
    assert_eq!(e.recovered(), *e.project);

    let edited = Arc::make_mut(&mut e.project);
    edited.notes = "Deliver Friday".into();
    let bin = edited.add_bin("Selects", None);
    edited.new_sequence("Select", Default::default(), 1, 1, Some(bin));
    edited.root.remove_item(CUT);
    edited.items.remove(&CUT);
    e.checkpoint();
    assert_eq!(e.recovered(), *e.project);
}

#[test]
fn every_kind_of_project_recovers_as_a_snapshot_of_it_would() {
    let mut checked = 0;
    for entry in fs::read_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")).unwrap() {
        let path = entry.unwrap().path();
        let Some(Ok(loaded)) = path.extension().is_some_and(|ext| ext == "fcproj").then(|| filmcraft_format::decode(&fs::read(&path).unwrap())) else {
            continue;
        };
        let project = Arc::new(loaded.project);
        let dir = tempdir().unwrap();
        let mut latest = None;
        CheckpointStore::new(dir.path())
            .write(&project, |c| {
                latest = Some(c.clone());
                Ok(())
            })
            .unwrap();
        let snapshot = filmcraft_format::decode(&filmcraft_format::encode(&project, false)).unwrap().project;
        assert_eq!(load_checkpoint(dir.path(), &latest.unwrap()).unwrap().project, snapshot, "{}", path.display());
        checked += 1;
    }
    assert!(checked > 5, "{checked}");
}

#[test]
fn until_a_checkpoint_is_noted_the_one_before_it_recovers() {
    let mut e = Editing::new();
    assert!(e.store.write(&e.project.clone(), full).is_err());
    e.checkpoint();
    let first = e.project.clone();

    // Stopped before it was noted, and after.
    e.trim(42);
    assert_eq!(e.store.write(&e.project.clone(), full).unwrap_err().kind(), io::ErrorKind::StorageFull);
    assert_eq!(e.recovered(), *first);
    let marker = e.marker();
    e.trim(43);
    let noted = e.project.clone();
    assert!(e.store.write(&noted, |c| note(&marker, c).and_then(|()| full(c))).is_err());
    assert_eq!(e.recovered(), *noted);

    // Whatever was noted isn't written over, and the next checkpoint goes on from there.
    e.trim(44);
    assert!(e.store.write(&e.project.clone(), full).is_err());
    assert_eq!(e.recovered(), *noted);
    e.checkpoint();
    assert_eq!(e.recovered(), *e.project);
}

#[test]
fn checkpoints_of_a_long_session_stay_small() {
    let mut e = Editing::new();
    let first = e.checkpoint();
    let mut file = e.files();
    let mut new_files = 0;
    for frame in 1..400 {
        e.trim(frame);
        // A new file that isn't noted doesn't take the old one with it.
        let unnoted = e.recovered();
        let before = e.files();
        if frame % 7 == 0 {
            assert!(e.store.write(&e.project.clone(), full).is_err());
            assert!(before.iter().all(|path| e.files().contains(path)));
            assert_eq!(e.recovered(), unnoted);
        }
        e.checkpoint();
        assert_eq!(e.files().len(), 1);
        new_files += usize::from(e.files() != file);
        file = e.files();
        assert!(e.size() <= 3 * first + (300 << 10), "{} at {frame}", e.size());
    }
    assert!(new_files > 1, "{new_files}");
    assert_eq!(e.recovered(), *e.project);
}

#[test]
fn a_damaged_checkpoint_is_refused() {
    let mut e = Editing::new();
    e.checkpoint();
    Arc::make_mut(&mut e.project).notes = "Deliver Friday".into();
    e.checkpoint();
    let (latest, [path]) = (e.latest(), <[PathBuf; 1]>::try_from(e.files()).unwrap());
    let good = fs::read(&path).unwrap();
    let refused = || load_checkpoint(e.dir.path(), &latest).is_err();
    for at in [0, good.len() / 2, good.len() - 1] {
        let mut bad = good.clone();
        bad[at] ^= 1;
        fs::write(&path, &bad).unwrap();
        // Whatever is out of date doesn't matter.
        assert!(refused() || load_checkpoint(e.dir.path(), &latest).unwrap().project == *e.project);
    }
    // It still reads, as something else.
    let mut notes = good.clone();
    let at = notes.windows(6).rposition(|word| word == b"Friday").unwrap();
    notes[at..at + 6].copy_from_slice(b"Monday");
    let mut last = good.clone();
    *last.last_mut().unwrap() ^= 1;
    for bad in [&notes[..], &last[..], &good[..good.len() - 1], &[]] {
        fs::write(&path, bad).unwrap();
        assert!(refused());
    }
    fs::write(&path, &good).unwrap();
    assert!(!refused());
    let marker = serde_json::to_value(&latest).unwrap();
    for (field, value) in [("/file", 99), ("/index/len", u64::MAX), ("/index/start", u64::MAX)] {
        let mut bad = marker.clone();
        *bad.pointer_mut(field).unwrap() = value.into();
        assert!(load_checkpoint(e.dir.path(), &serde_json::from_value(bad).unwrap()).is_err(), "{field}");
    }
}

#[test]
fn a_new_session_leaves_a_file_it_did_not_make_until_its_own_is_noted() {
    let mut e = Editing::new();
    e.checkpoint();
    let old = e.project.clone();
    e.store = CheckpointStore::new(e.dir.path());
    e.trim(42);
    assert!(e.store.write(&e.project.clone(), full).is_err());
    assert_eq!(e.recovered(), *old);
    e.checkpoint();
    assert_eq!((e.recovered(), e.files().len()), (Project::clone(&e.project), 1));

    // One that disappeared is written again.
    fs::remove_file(&e.files()[0]).unwrap();
    e.checkpoint();
    assert_eq!(e.recovered(), *e.project);

    // So is one that a copy of it took the place of, which the session wouldn't write to.
    e.trim(43);
    e.checkpoint();
    let [path] = <[PathBuf; 1]>::try_from(e.files()).unwrap();
    let copy = e.dir.path().join("copy");
    fs::copy(&path, &copy).unwrap();
    fs::remove_file(&path).unwrap();
    fs::rename(&copy, &path).unwrap();
    e.trim(44);
    e.checkpoint();
    assert_eq!((e.recovered(), e.files().len()), (Project::clone(&e.project), 1));
    e.trim(45);
    e.checkpoint();
    assert_eq!(e.recovered(), *e.project);

    e.store.clear().unwrap();
    assert!(e.files().is_empty() && e.marker().exists());
    e.checkpoint();
    assert_eq!(e.recovered(), *e.project);
}
