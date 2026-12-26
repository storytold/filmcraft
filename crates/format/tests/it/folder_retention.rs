//! Cleaning up a folder's earlier versions.
use super::folder_session::{Feature, opened, trim, without};
use filmcraft_format::project_folder::{
    Departure, DepartureCut, FolderSnapshot, ROOT, RetentionPolicy, TransferSave, clean_up, history, keep_version, rescue, retention_policy,
    set_retention_policy,
};
use filmcraft_project::{BinEntry, ItemId, Project};
use std::{fs, io, path::Path, thread};

fn limit(folder: &Path, max_bin_backups: u32, versions_per_bin: u32) {
    set_retention_policy(folder, RetentionPolicy { enabled: true, max_bin_backups, versions_per_bin }).unwrap();
}

/// The versions in the history, newest first.
fn versions(folder: &Path) -> Vec<String> {
    let mut versions = Vec::new();
    history(folder, |_, hash| {
        versions.push(hash.to_owned());
        Ok(())
    })
    .unwrap();
    versions
}

/// The start of `sequence` in the version `revision`.
fn rescued(f: &Feature, revision: &str, sequence: ItemId) -> io::Result<i64> {
    let out = f.folder.with_file_name("rescued.fcproj");
    rescue(&f.folder, revision, sequence.0, &out)?;
    let project = filmcraft_format::decode(&fs::read(&out)?).unwrap().project;
    fs::remove_file(out)?;
    Ok(project.sequence(sequence).unwrap().start_timecode)
}

/// The name of the record the live revision has of the cut.
fn cut_record(f: &Feature) -> String {
    let manifest: serde_json::Value = serde_json::from_slice(&fs::read(f.folder.join(ROOT)).unwrap()).unwrap();
    let items = manifest["items"].as_array().unwrap();
    items.iter().find(|item| item[0] == f.cut.0).unwrap()[1].as_str().unwrap().to_owned()
}

impl Feature {
    /// Save a trim of `sequence`, and return the revision.
    fn save_trim(&mut self, sequence: ItemId, frame: i64) -> String {
        let mut next = self.saved.clone();
        trim(&mut next, sequence, frame);
        self.save(&next, &TransferSave::default()).revision
    }
}

#[test]
fn a_mismatched_live_item_cannot_retire_recoverable_cuts() {
    check_damaged_head(false);
}

#[test]
fn a_missing_referenced_item_cannot_retire_recoverable_cuts() {
    check_damaged_head(true);
}

fn check_damaged_head(remove: bool) {
    let mut f = Feature::new();
    let first = f.save_trim(f.cut, 1);
    for frame in 2..=5 {
        f.save_trim(f.cut, frame);
    }
    limit(&f.folder, 1, 1);
    let path = f.folder.join(ROOT);
    let original = fs::read(&path).unwrap();
    let mut manifest: serde_json::Value = serde_json::from_slice(&original).unwrap();
    let items = manifest["items"].as_array_mut().unwrap();
    let index = items.iter().position(|item| item[0] == f.cut.0).unwrap();
    if remove {
        items.remove(index);
    } else {
        items[index][0] = u64::MAX.into();
    }
    fs::write(&path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    assert!(FolderSnapshot::open(&path).is_err());
    let before = versions(&f.folder);
    assert!(clean_up(&f.folder).is_err());
    assert_eq!(versions(&f.folder), before);
    assert_eq!(rescued(&f, &first, f.cut).unwrap(), 1);

    fs::write(&path, original).unwrap();
    assert!(clean_up(&f.folder).unwrap() > 0);
    assert_eq!(opened(&f.folder).sequence(f.cut).unwrap().start_timecode, 5);
}

#[test]
fn the_oldest_versions_past_the_limit_go() {
    let mut f = Feature::new();
    let packed = f.session.revision().to_owned();
    let saved: Vec<_> = (1..=6).map(|frame| f.save_trim(f.cut, frame)).collect();
    assert_eq!(clean_up(&f.folder).unwrap(), 0, "under the limit");
    assert_eq!(versions(&f.folder).len(), 7);

    keep_version(&f.folder, &saved[0], true).unwrap();
    limit(&f.folder, 2, 100);
    // The trims and the packed cut, but for the live one, the one kept and the two in the limit.
    assert_eq!(clean_up(&f.folder).unwrap(), 3);
    assert_eq!(versions(&f.folder), [5, 4, 3, 0].map(|n| saved[n].clone()));
    for (n, revision) in saved.iter().enumerate() {
        let cut = rescued(&f, revision, f.cut);
        if matches!(n, 1 | 2) {
            assert!(cut.unwrap_err().to_string().contains("outside the current project history"));
            assert!(keep_version(&f.folder, revision, true).is_err());
        } else {
            assert_eq!(cut.unwrap(), n as i64 + 1);
        }
    }
    assert!(rescued(&f, &packed, f.cut).is_err());
    assert_eq!(opened(&f.folder), f.saved);
    assert_eq!(clean_up(&f.folder).unwrap(), 0);

    // The session that was open goes on saving, and a cut that was retired can come back.
    f.save_trim(f.cut, 2);
    assert_eq!(clean_up(&f.folder).unwrap(), 1);
    // One that's no longer kept goes with the next.
    keep_version(&f.folder, &saved[0], false).unwrap();
    f.save_trim(f.cut, 9);
    assert_eq!(clean_up(&f.folder).unwrap(), 2);
    assert_eq!(versions(&f.folder).len(), 3);
}

#[test]
fn a_bin_saved_once_keeps_its_backup_while_another_is_saved_often() {
    let mut f = Feature::new();
    let select = *f.saved.items.keys().find(|id| **id != f.cut && **id != f.master).unwrap();
    f.save_trim(f.cut, 1);
    // Both bins at once.
    let before_both = f.session.revision().to_owned();
    let mut both = f.saved.clone();
    trim(&mut both, f.cut, 2);
    trim(&mut both, select, 2);
    f.save(&both, &TransferSave::default());
    let saved: Vec<_> = (3..=6).map(|frame| f.save_trim(f.cut, frame)).collect();

    limit(&f.folder, 100, 2);
    clean_up(&f.folder).unwrap();
    assert_eq!(versions(&f.folder), [&saved[3], &saved[2], &saved[1], &before_both].map(Clone::clone));
    assert_eq!(rescued(&f, &before_both, select).unwrap(), 0);
}

#[test]
fn saves_that_change_no_bin_count_too() {
    let mut f = Feature::new();
    for n in 0..5 {
        let mut noted = f.saved.clone();
        noted.notes = format!("Take {n}");
        f.save(&noted, &TransferSave::default());
    }
    limit(&f.folder, 2, 2);
    clean_up(&f.folder).unwrap();
    assert_eq!(versions(&f.folder).len(), 3);
    assert_eq!(opened(&f.folder), f.saved);
}

#[test]
fn what_a_sequence_move_relies_on_stays() {
    let mut f = Feature::new();
    limit(&f.folder, 1, 1);
    f.save_trim(f.cut, 7);
    let source = f.save_trim(f.cut, 0);
    // The cut is dragged out and trimmed, as it was once saved, and the bin it left isn't saved:
    // something else is.
    let mut left = f.saved.clone();
    trim(&mut left, f.cut, 7);
    for frame in 1..=3 {
        let mut next = f.saved.clone();
        trim(&mut next, f.master, frame);
        f.save(&next, &TransferSave { pending_sources: Some([source.clone()].into()), ..Default::default() });
        clean_up(&f.folder).unwrap();
    }
    let kept = versions(&f.folder);
    assert_eq!((kept.len(), kept.last()), (3, Some(&source)));

    // Then that bin is saved.
    let mut removed = f.saved.clone();
    removed.root.remove_item(f.cut);
    let departure = Departure { sequence: f.cut, source: f.cuts, destination: f.selects, saved_source: &source, cut: DepartureCut::Working(&left) };
    let backup = f.save(&removed, &TransferSave { departures: vec![departure], ..Default::default() }).move_backups.remove(0);
    assert_ne!(backup.snapshot, source);
    for frame in 4..=6 {
        f.save_trim(f.master, frame);
        clean_up(&f.folder).unwrap();
    }
    assert_eq!(rescued(&f, &source, f.cut).unwrap(), 0);
    assert_eq!(rescued(&f, &backup.snapshot, f.cut).unwrap(), 7);

    // A save that says nothing about it leaves what a move needs, and one that has nothing else to
    // save still records it. A move that came to nothing holds on to nothing.
    let held = f.session.revision().to_owned();
    f.save_trim(f.master, 7);
    let sources = |sources: &[&String]| TransferSave { pending_sources: Some(sources.iter().copied().cloned().collect()), ..Default::default() };
    let before = f.session.revision().to_owned();
    f.save(&f.saved.clone(), &sources(&[&held]));
    assert_ne!(f.session.revision(), before);
    let published = f.session.revision().to_owned();
    f.save(&f.saved.clone(), &sources(&[&held]));
    f.save(&f.saved.clone(), &sources(&[]));
    assert_eq!(f.session.revision(), published, "nothing more to record");
    for frame in 8..=9 {
        f.save_trim(f.master, frame);
        clean_up(&f.folder).unwrap();
        assert!(versions(&f.folder).contains(&held));
    }
    let mut next = f.saved.clone();
    trim(&mut next, f.master, 10);
    f.save(&next, &sources(&[]));
    clean_up(&f.folder).unwrap();
    assert!(!versions(&f.folder).contains(&held));
}

#[test]
fn a_folder_missing_records_is_left_alone() {
    let mut f = Feature::new();
    let packed = f.session.revision().to_owned();
    let record = cut_record(&f);
    for frame in 1..=4 {
        f.save_trim(f.cut, frame);
    }
    keep_version(&f.folder, &packed, true).unwrap();
    limit(&f.folder, 1, 1);
    let path = f.folder.join(record);
    let bytes = fs::read(&path).unwrap();
    let folder = f.folder.clone();
    let names = || fs::read_dir(&folder).unwrap().count();
    let before = names();
    let refused = |f: &Feature| clean_up(&f.folder).unwrap_err().to_string();
    fs::write(&path, b"").unwrap();
    assert!(refused(&f).contains("missing records"));
    fs::remove_file(&path).unwrap();
    assert!(refused(&f).contains("missing records"));
    fs::create_dir(&path).unwrap();
    assert!(refused(&f).contains("missing records"));
    assert_eq!((names(), versions(&f.folder).len()), (before, 5));
    fs::remove_dir(&path).unwrap();
    fs::write(path, bytes).unwrap();

    // So is one whose live version is damaged. Here its latest backup is too, so that only an older
    // version opens.
    let mut noted = f.saved.clone();
    noted.notes = "Locked".into();
    f.save(&noted, &TransferSave::default());
    let path = f.folder.join(cut_record(&f));
    let bytes = fs::read(&path).unwrap();
    let before = names();
    let mut other = bytes.clone();
    other[0] ^= 1;
    for damaged in [&bytes[..0], &bytes[..bytes.len() - 1], &other] {
        fs::write(&path, damaged).unwrap();
        assert!(refused(&f).contains("damaged record"));
        let versions = versions(&f.folder);
        assert_eq!((names(), versions.len()), (before, 6));
        assert!(rescued(&f, &versions[1], f.cut).is_err());
        assert_eq!(rescued(&f, &versions[2], f.cut).unwrap(), 3);
    }
    fs::write(path, bytes).unwrap();
    assert_eq!(clean_up(&f.folder).unwrap(), 3);

    // Whatever can be read can still be recovered when the catalog can't.
    fs::write(f.folder.join("recovery-retention.json"), b"damaged").unwrap();
    assert!(clean_up(&f.folder).is_err());
    assert_eq!(rescued(&f, &packed, f.cut).unwrap(), 0);
}

/// Such as one that another program has open, on Windows.
#[test]
fn a_record_that_could_not_be_deleted_goes_the_next_time() {
    let mut f = Feature::new();
    f.save_trim(f.cut, 1);
    let path = f.folder.join(cut_record(&f));
    for frame in 2..=5 {
        f.save_trim(f.cut, frame);
    }
    limit(&f.folder, 1, 1);
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    assert!(clean_up(&f.folder).is_err());
    fs::remove_dir(&path).unwrap();
    fs::write(&path, b"{}").unwrap();
    assert_eq!(clean_up(&f.folder).unwrap(), 1);
    assert!(!path.exists());
    assert_eq!(clean_up(&f.folder).unwrap(), 0);
    assert_eq!(opened(&f.folder), f.saved);
}

#[test]
fn the_limits_are_the_folders_own() {
    let f = Feature::new();
    assert_eq!(retention_policy(&f.folder).unwrap(), RetentionPolicy::default());
    let off = RetentionPolicy { enabled: false, max_bin_backups: 1, versions_per_bin: 1 };
    set_retention_policy(&f.folder, off).unwrap();
    assert_eq!(retention_policy(&f.folder).unwrap(), off);
    assert!(set_retention_policy(&f.folder, RetentionPolicy { max_bin_backups: 0, ..off }).is_err());
    let mut f = f;
    f.save_trim(f.cut, 1);
    f.save_trim(f.cut, 2);
    assert_eq!(clean_up(&f.folder).unwrap(), 0);
    assert_eq!(versions(&f.folder).len(), 3);
}

/// Each save goes in, whatever cleanup is doing, and everything it saved stays.
#[test]
fn saving_goes_on_during_a_cleanup() {
    let mut f = Feature::new();
    limit(&f.folder, 3, 3);
    let extra: Vec<_> = (0..60).collect();
    let mut many = f.saved.clone();
    let ids: Vec<_> = extra.iter().map(|n| many.new_sequence(&format!("Reel {n}"), Default::default(), 1, 1, Some(f.cuts))).collect();
    f.save(&many, &TransferSave::default());
    let trim_all = |f: &Feature, frame| -> Project {
        let mut next = f.saved.clone();
        ids.iter().for_each(|id| trim(&mut next, *id, frame));
        next
    };
    for frame in 1..=8 {
        let next = trim_all(&f, frame);
        f.save(&next, &TransferSave::default());
    }
    let folder = f.folder.clone();
    let cleaner = thread::spawn(move || (0..4).map(|_| clean_up(&folder).unwrap()).sum::<usize>());
    for frame in (1..=8).rev().chain(1..=4) {
        let next = trim_all(&f, frame); // as records that may be going just then
        f.save(&next, &TransferSave::default());
    }
    assert!(cleaner.join().unwrap() > 0);
    clean_up(&f.folder).unwrap();
    assert_eq!(opened(&f.folder), f.saved);
    for revision in versions(&f.folder) {
        rescued(&f, &revision, ids[0]).unwrap();
    }
}

/// A folder saved before backups were counted.
#[test]
fn versions_from_before_the_limits_go_after_newer_ones() {
    let mut f = Feature::new();
    f.save_trim(f.cut, 1);
    f.save_trim(f.cut, 2);
    let path = f.folder.join(ROOT);
    let mut manifest: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert!(manifest["revision"].as_object_mut().unwrap().remove("bin_backups").is_some());
    fs::write(&path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    f.session = filmcraft_format::project_folder::FolderSnapshot::open(&path).unwrap().0;
    for frame in 3..=5 {
        f.save_trim(f.cut, frame);
    }
    limit(&f.folder, 2, 2);
    clean_up(&f.folder).unwrap();
    assert_eq!(versions(&f.folder).len(), 3);
}

#[test]
fn a_deleted_bin_is_a_version_of_it() {
    let mut f = Feature::new();
    let revision = f.session.revision().to_owned();
    let mut gone = without(&f.saved.clone(), f.cut);
    gone.root.children.retain(|entry| !matches!(entry, BinEntry::Bin(bin) if bin.id == f.cuts));
    f.save(&gone, &TransferSave::default());
    limit(&f.folder, 100, 1);
    for frame in 1..=3 {
        f.save_trim(f.master, frame);
    }
    clean_up(&f.folder).unwrap();
    assert!(versions(&f.folder).contains(&revision), "the only backup of the deleted bin");
    assert_eq!(rescued(&f, &revision, f.cut).unwrap(), 0);
}

#[test]
fn confirmed_cleanup_retires_versions_even_when_no_records_can_be_deleted() {
    use filmcraft_format::project_folder::{CleanupOutcome, clean_up_confirmed, preview_cleanup};
    let mut f = Feature::new();
    let packed = f.session.revision().to_owned();
    // Only two cuts alternate, so the remaining two saves still use every record.
    let original = f.saved.sequence(f.cut).unwrap().start_timecode;
    f.save_trim(f.cut, original + 1);
    let previous = f.save_trim(f.cut, original);
    let live = f.save_trim(f.cut, original + 1);
    limit(&f.folder, 1, 1);
    let (versions_due, records, token) = preview_cleanup(&f.folder, &live).unwrap().unwrap();
    assert_eq!((versions_due, records), (2, 0));
    assert!(versions(&f.folder).contains(&packed));
    assert_eq!(clean_up_confirmed(&f.folder, &token, &Default::default()).unwrap(), CleanupOutcome::Completed(0));
    assert_eq!(versions(&f.folder), [live, previous]);
    assert_eq!(opened(&f.folder), f.saved);
}
