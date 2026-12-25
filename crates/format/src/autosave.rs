//! Auto-save file naming and rotation (Premiere behaviour).
//!
//! Auto-saves go to an `Auto-Save` folder next to the project, named
//! `<project name>-YYYY-MM-DD_HH-MM-SS-<unix seconds>.fcproj` (local wall-clock time, then the real
//! time that orders the files). If multiple saves have the same timestamp, `-collision-N` is appended.
//! After each write the oldest files of that project beyond the "Maximum Project Versions" limit are
//! deleted. Only files whose name is exactly `<name>-<timestamp>.fcproj`,
//! `<name>-<timestamp>-<unix seconds>.fcproj` or `<name>-<timestamp>-<unix seconds>-collision-N.fcproj`
//! are ever touched.

use std::collections::BTreeMap;
use std::fs;
use std::hash::Hasher as _;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

/// The folder name used next to a project.
pub const AUTO_SAVE_DIR: &str = "Auto-Save";

/// `Auto-Save` folder for a project file.
pub fn auto_save_dir(project_path: &Path) -> PathBuf {
    project_path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new(".")).join(AUTO_SAVE_DIR)
}

/// A file-name-safe version of a project name (path separators and control characters replaced).
pub fn file_stem(name: &str) -> String {
    let s: String = name.chars().map(|c| if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control() { '_' } else { c }).collect();
    let s = s.trim().trim_matches('.').to_string();
    if s.is_empty() { "Untitled".into() } else { s }
}

/// Unix seconds → (proleptic Gregorian year, the same wall-clock instant moved into chrono's range
/// by whole 400-year cycles). The Gregorian calendar repeats every 400 years (146_097 days), so
/// month, day and time of day come from chrono and only the year is carried, which keeps every
/// `i64` exact instead of collapsing out-of-range years to the epoch.
fn utc_parts(secs: i64) -> (i64, chrono::NaiveDateTime) {
    use chrono::Datelike;
    let (days, sod) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let (cycles, rest) = (days.div_euclid(146_097), days.rem_euclid(146_097));
    // `rest + 719_163` (1970-01-01 is CE day 719_163) is always a valid CE day, and `sod` < 86_400.
    let date = i32::try_from(rest + 719_163).ok().and_then(chrono::NaiveDate::from_num_days_from_ce_opt);
    let time = u32::try_from(sod).ok().and_then(|s| chrono::NaiveTime::from_num_seconds_from_midnight_opt(s, 0));
    match (date, time) {
        (Some(d), Some(t)) => {
            let y = i128::from(d.year()) + i128::from(cycles) * 400;
            (i64::try_from(y).unwrap_or(if y < 0 { i64::MIN } else { i64::MAX }), d.and_time(t))
        }
        _ => (1970, chrono::NaiveDateTime::default()), // unreachable
    }
}

/// Civil date-time (proleptic Gregorian) of a unix timestamp shifted by `offset_secs`.
/// Years far outside chrono's own range are preserved (the old hand-rolled conversion kept them);
/// only an overflowing `unix + offset_secs` shift (which the old code wrapped to garbage) reads as
/// the epoch.
pub fn civil(unix: i64, offset_secs: i32) -> (i64, u32, u32, u32, u32, u32) {
    use chrono::{Datelike, Timelike};
    let Some(s) = unix.checked_add(offset_secs as i64) else {
        return (1970, 1, 1, 0, 0, 0);
    };
    let (y, t) = utc_parts(s);
    (y, t.month(), t.day(), t.hour(), t.minute(), t.second())
}

/// `YYYY-MM-DD_HH-MM-SS` (the auto-save file-name stamp).
pub fn timestamp(unix: i64, offset_secs: i32) -> String {
    let (y, mo, d, h, mi, s) = civil(unix, offset_secs);
    format!("{y:04}-{mo:02}-{d:02}_{h:02}-{mi:02}-{s:02}")
}

/// `YYYY-MM-DD HH:MM:SS` for display.
pub fn display_time(unix: i64, offset_secs: i32) -> String {
    let (y, mo, d, h, mi, s) = civil(unix, offset_secs);
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}")
}

/// `<stem>-YYYY-MM-DD_HH-MM-SS-<unix seconds>.fcproj`. The local stamp is for people; the unix time
/// orders the files (the local clock can go back, or repeat an hour, when daylight saving time ends).
pub fn auto_save_name(name: &str, unix: i64, offset_secs: i32) -> String {
    format!("{}-{}-{unix}.fcproj", file_stem(name), timestamp(unix, offset_secs))
}

/// How many of its own files that were changed since a session passes over for another name.
const MAX_REPAIRED: usize = 10;

/// How many files of projects that can't be opened again are kept for one project name.
const MAX_UNOPENABLE: usize = 5;

/// What the names of the files for a project that can't be opened again start with. They are no
/// versions: they are not listed with them, and no good one is deleted for them.
fn unopenable_prefix(name: &str) -> String {
    format!("{} (cannot be opened ", file_stem(name))
}

fn is_stamp(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 19
        && b.iter().enumerate().all(|(i, c)| match i {
            4 | 7 | 13 | 16 => *c == b'-',
            10 => *c == b'_',
            _ => c.is_ascii_digit(),
        })
}

/// Parse an auto-save name into its wall-clock stamp, unix time and collision number.
fn parse_stamp(s: &str) -> Option<(&str, Option<i64>, Option<u64>)> {
    if is_stamp(s) {
        return Some((s, None, None));
    }
    let stamp = s.get(..19).filter(|st| is_stamp(st))?;
    let rest = s.get(19..)?.strip_prefix('-')?;
    let (unix_digits, collision) = match rest.split_once("-collision-") {
        Some((unix, collision)) => (unix, Some(collision)),
        None => (rest, None),
    };
    let unix: i64 = unix_digits.parse().ok()?;
    if unix.to_string() != unix_digits {
        return None;
    }
    let collision = match collision {
        Some(digits) => {
            let n: u64 = digits.parse().ok()?;
            if n.to_string() != digits {
                return None;
            }
            Some(n)
        }
        None => None,
    };
    Some((stamp, Some(unix), collision))
}

/// Auto-saves of project `name` in `dir`, oldest first (by real time, not by the local clock; files
/// without a unix time in their name are older than those with one).
pub fn list_auto_saves(dir: &Path, name: &str) -> Vec<PathBuf> {
    let prefix = format!("{}-", file_stem(name));
    let Ok(rd) = fs::read_dir(dir) else { return Vec::new() };
    let mut v: Vec<(Option<i64>, String, Option<u64>, PathBuf)> = rd
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let f = e.file_name().to_string_lossy().into_owned();
            let (stamp, unix, collision) = parse_stamp(f.strip_prefix(&prefix)?.strip_suffix(".fcproj")?)?;
            Some((unix, stamp.to_string(), collision, e.path()))
        })
        .collect();
    v.sort();
    v.into_iter().map(|(_, _, _, p)| p).collect()
}

/// What this process last wrote to each file for a project that can't be opened again: for which
/// session and which project it had open (a `Weak`, so that no later one gets its address), and a
/// hash of it.
static UNOPENABLE_WRITTEN: Mutex<BTreeMap<PathBuf, (String, Weak<()>, u64)>> = Mutex::new(BTreeMap::new());

fn hash_of(data: &[u8]) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    h.write(data);
    h.finish()
}

/// Write `data`, a project that can't be opened again, to the file the session `session` has for it
/// in `dir`. One that isn't as the session last wrote it was repaired, or is being, and one it wrote
/// for another project than `document` is the only copy of that: it stays, and the next name is
/// used. Older files are cleaned up ([`remove_old_unopenable`]).
///
/// `private`: `dir` is FilmCraft's own, where a project's folder does not say who may read it. On
/// Unix the file, and a folder made for it, are then for this account only, as in the recovery journal.
pub fn write_unopenable(dir: &Path, name: &str, session: &str, document: &Arc<()>, data: &[u8], private: bool) -> io::Result<PathBuf> {
    let mut folder = fs::DirBuilder::new();
    folder.recursive(true);
    #[cfg(unix)]
    if private {
        std::os::unix::fs::DirBuilderExt::mode(&mut folder, 0o700);
    }
    folder.create(dir)?;
    let prefix = unopenable_prefix(name);
    let document = Arc::downgrade(document);
    let mut written = UNOPENABLE_WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
    let mut unreadable = None;
    let mut is_free = |path: &Path| match fs::read(path) {
        Ok(found) => written.get(path).is_some_and(|(by, of, hash)| by == session && of.ptr_eq(&document) && *hash == hash_of(&found)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => true,
        Err(e) => {
            unreadable = Some(e);
            false
        }
    };
    let names = std::iter::once(String::new()).chain((2..=MAX_REPAIRED + 1).map(|n| format!("-{n}")));
    let path = names.map(|n| dir.join(format!("{prefix}{session}{n}).fcproj"))).find(|path| is_free(path));
    let Some(path) = path else {
        return Err(unreadable.unwrap_or_else(|| io::Error::new(io::ErrorKind::AlreadyExists, "every name for it is taken")));
    };
    if private && !cfg!(target_arch = "wasm32") {
        crate::atomic_write_no_follow(&path, data)?
    } else {
        crate::atomic_write(&path, data)?
    }
    written.insert(path.clone(), (session.to_owned(), document, hash_of(data)));
    // with the lock still held, so that no other session of this process writes one meanwhile
    remove_old_unopenable(dir, &prefix, &path);
    Ok(path)
}

/// Delete the oldest files for projects that can't be opened again beyond the last few. Not `keep`,
/// not one that opens or that a newer build may open, and not one of the last day, which may be of
/// a FilmCraft that still runs.
fn remove_old_unopenable(dir: &Path, prefix: &str, keep: &Path) {
    let ours = |f: &str| {
        f.strip_prefix(prefix)
            .and_then(|rest| rest.strip_suffix(").fcproj"))
            .is_some_and(|session| !session.is_empty() && session.bytes().all(|b| b.is_ascii_digit() || b == b'-'))
    };
    let mut others: Vec<_> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .filter(|e| e.path() != keep && e.file_name().to_str().is_some_and(ours))
        .filter_map(|e| Some((e.metadata().ok().filter(|m| m.is_file())?.modified().ok()?, e.path())))
        .collect();
    others.sort();
    let extra = (others.len() + 1).saturating_sub(MAX_UNOPENABLE);
    for (modified, old) in others.into_iter().take(extra) {
        let is_old = modified.elapsed().is_ok_and(|age| age > Duration::from_secs(24 * 60 * 60));
        if is_old
            && fs::read(&old).is_ok_and(|data| matches!(crate::decode(&data), Err(crate::FormatError::Corrupt(_))))
            && let Err(e) = fs::remove_file(&old)
        {
            log::warn!("cannot delete {}: {e}", old.display());
        }
    }
}

/// Delete the oldest auto-saves of `name` so at most `max` remain. Returns the deleted paths.
/// A file that cannot be deleted is logged and skipped, so one stuck file does not stop rotation.
pub fn rotate(dir: &Path, name: &str, max: usize) -> io::Result<Vec<PathBuf>> {
    Ok(rotate_keeping(dir, name, max, None))
}

/// [`rotate`], never deleting `keep`: the auto-save just written stays even when its time sorts
/// before the files already on disk (the clock went backwards).
fn rotate_keeping(dir: &Path, name: &str, max: usize, keep: Option<&Path>) -> Vec<PathBuf> {
    let all = list_auto_saves(dir, name);
    let n = all.len().saturating_sub(max.max(1));
    let mut gone = Vec::new();
    for p in all.into_iter().filter(|p| Some(p.as_path()) != keep).take(n) {
        match fs::remove_file(&p) {
            Ok(()) => gone.push(p),
            Err(e) => log::warn!("auto-save rotation: cannot delete {}: {e}", p.display()),
        }
    }
    gone
}

/// Write one auto-save (atomically) into `dir` and rotate. Returns the new file.
pub fn write_auto_save(dir: &Path, name: &str, unix: i64, offset_secs: i32, data: &[u8], max: usize) -> io::Result<PathBuf> {
    fs::create_dir_all(dir)?;
    let base = auto_save_name(name, unix, offset_secs);
    let base_stem = base.trim_end_matches(".fcproj");
    let collision_prefix = format!("{base_stem}-collision-");
    // Continue after the highest collision already on disk: a lower free number (one rotation has
    // removed) would sort before the newer saves and be rotated away as the oldest.
    let highest = fs::read_dir(dir)?
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| {
            let file_name = entry.file_name();
            let digits = file_name.to_str()?.strip_prefix(&collision_prefix)?.strip_suffix(".fcproj")?;
            let n = digits.parse::<u64>().ok()?;
            (n.to_string() == digits).then_some(n)
        })
        .max();
    let exhausted = || io::Error::other("auto-save name exhausted");
    let mut collision = match highest {
        Some(n) => n.checked_add(1).ok_or_else(exhausted)?,
        None => 1,
    };
    let mut path = dir.join(&base);
    if highest.is_some() {
        path = dir.join(format!("{base_stem}-collision-{collision}.fcproj"));
        collision = collision.checked_add(1).ok_or_else(exhausted)?;
    }
    loop {
        match crate::atomic_write_new(&path, data) {
            Ok(()) => break,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                path = dir.join(format!("{base_stem}-collision-{collision}.fcproj"));
                collision = collision.checked_add(1).ok_or_else(exhausted)?;
            }
            Err(e) => return Err(e),
        }
    }
    rotate_keeping(dir, name, max, Some(&path));
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each session has its own file, the last few stay, and one that was repaired is never deleted.
    #[test]
    fn unopenable_projects_are_kept_apart_and_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let one = Arc::new(());
        let write = |session: &str, data: &[u8], age: u64| {
            let path = write_unopenable(dir.path(), "Film", session, &one, data, false).unwrap();
            let time = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000 + age);
            fs::File::options().write(true).open(&path).unwrap().set_modified(time).unwrap();
            path
        };
        let good = crate::encode(&filmcraft_project::Project::new("Film"), false);
        let repaired = write("0", &good, 0);
        let newer = String::from_utf8(good.clone()).unwrap().replacen(&format!("\"schema_version\":{}", crate::SCHEMA_VERSION), "\"schema_version\":99999", 1);
        assert!(matches!(crate::decode(newer.as_bytes()), Err(crate::FormatError::TooNew { .. })));
        let newer = write("0-1", newer.as_bytes(), 0);
        let named = write("by hand", b"broken", 0);
        let version = write_auto_save(dir.path(), "Film", 5, 0, b"version", 1).unwrap();
        let other = write_unopenable(dir.path(), "Film 2", "1", &one, b"other", false).unwrap();
        let broken: Vec<_> = (1..=8).map(|n| write(&n.to_string(), b"broken", n)).collect();
        assert_eq!(write("8", b"newer", 8), broken[7], "a session writes over its own");
        assert_eq!(fs::read(&broken[7]).unwrap(), b"newer");
        assert!(repaired.is_file() && newer.is_file() && named.is_file() && version.is_file() && other.is_file());
        let left: Vec<_> = broken.iter().map(|p| p.is_file()).collect();
        assert_eq!(left, [false, false, false, true, true, true, true, true], "the last five");
        assert_eq!(list_auto_saves(dir.path(), "Film"), [version]);
        // another FilmCraft may still run that wrote a file today
        let today: Vec<_> = (10..=18).map(|n| write_unopenable(dir.path(), "Film", &n.to_string(), &one, b"broken", false).unwrap()).collect();
        assert!(today.iter().all(|p| p.is_file()));
    }

    /// A file that is no more as the session wrote it is someone's repair, finished or not.
    #[test]
    fn a_repaired_file_is_not_written_over_by_its_own_session() {
        let dir = tempfile::tempdir().unwrap();
        let one = Arc::new(());
        let write = |data: &[u8]| write_unopenable(dir.path(), "Film", "7-1", &one, data, false).unwrap();
        let first = write(b"broken");
        assert_eq!(write(b"still broken"), first);
        fs::write(&first, b"half repaired").unwrap();
        let second = write(b"broken again");
        assert!(second.ends_with("Film (cannot be opened 7-1-2).fcproj"), "{second:?}");
        assert_eq!(write(b"and again"), second);
        assert_eq!((fs::read(&first).unwrap(), fs::read(&second).unwrap()), (b"half repaired".to_vec(), b"and again".to_vec()));
        // the third session of one second and process has the name the first uses second
        assert_ne!(write_unopenable(dir.path(), "Film", "7-1-2", &one, b"other", false).unwrap(), second);
        fs::remove_file(&first).unwrap();
        assert_eq!(write(b"broken"), first, "a name that is free again");
        // when all are taken it says so, and writes over none
        for n in 0..=MAX_REPAIRED {
            let mine = write_unopenable(dir.path(), "Full", "8", &one, b"broken", false).unwrap();
            fs::write(mine, format!("repair {n}")).unwrap();
        }
        let e = write_unopenable(dir.path(), "Full", "8", &one, b"broken", false).unwrap_err();
        assert!(e.to_string().contains("every name for it is taken"), "{e}");
        let repairs = fs::read_dir(dir.path()).unwrap().filter(|e| fs::read(e.as_ref().unwrap().path()).unwrap().starts_with(b"repair ")).count();
        assert_eq!(repairs, MAX_REPAIRED + 1);
    }

    /// A name that can't be looked at is not said to be taken: the reason is the system's.
    #[test]
    fn a_name_the_system_refuses_is_not_said_to_be_taken() {
        let dir = tempfile::tempdir().unwrap();
        let e = write_unopenable(dir.path(), &"n".repeat(300), "1", &Arc::new(()), b"broken", false).unwrap_err();
        assert!(!e.to_string().contains("taken"), "{e}");
        assert_ne!(e.kind(), io::ErrorKind::AlreadyExists);
    }

    /// In FilmCraft's own folder nobody else may read the file, as nobody else may read the journal.
    #[cfg(unix)]
    #[test]
    fn a_private_file_is_for_this_account_only() {
        use std::os::unix::fs::PermissionsExt as _;
        let root = tempfile::tempdir().unwrap();
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let dir = root.path().join("data").join(AUTO_SAVE_DIR);
        let one = Arc::new(());
        for data in [b"broken", b"newer!"] {
            let path = write_unopenable(&dir, "Film", "11-1", &one, data, true).unwrap();
            assert_eq!((mode(&path), mode(&dir)), (0o600, 0o700));
        }
    }

    /// Two projects of one name that a session has open one after the other, with one folder for
    /// both: the copy of the first is not written over by the second.
    #[test]
    fn another_project_of_the_same_name_has_a_file_of_its_own() {
        let dir = tempfile::tempdir().unwrap();
        let write = |document: &Arc<()>, data: &[u8]| write_unopenable(dir.path(), "Film", "9-1", document, data, false).unwrap();
        let one = Arc::new(());
        let first = write(&one, b"one");
        drop(one);
        let two = Arc::new(());
        let second = write(&two, b"two");
        assert_ne!(second, first);
        assert_eq!(write(&two, b"two again"), second);
        assert_eq!((fs::read(&first).unwrap(), fs::read(&second).unwrap()), (b"one".to_vec(), b"two again".to_vec()));
    }

    #[test]
    fn civil_dates() {
        assert_eq!(timestamp(0, 0), "1970-01-01_00-00-00");
        // 2026-09-30 13:45:07 UTC
        assert_eq!(timestamp(1_790_775_907, 0), "2026-09-30_13-45-07");
        assert_eq!(timestamp(1_790_775_907, 2 * 3600), "2026-09-30_15-45-07");
        assert_eq!(timestamp(1_790_775_907, -14 * 3600), "2026-09-29_23-45-07");
        assert_eq!(display_time(951_782_400, 0), "2000-02-29 00:00:00");
        assert_eq!(timestamp(-1, 0), "1969-12-31_23-59-59");
    }

    #[test]
    fn out_of_range_years_are_preserved_not_collapsed_to_the_epoch() {
        // The old hand-rolled conversion kept years far outside chrono's own range; the refactor
        // must too (reviewer FredApps). `10_000_000_000_000` s → 318857, not 1970.
        assert_eq!(timestamp(10_000_000_000_000, 0), "318857-05-20_17-46-40");
        assert_eq!(display_time(10_000_000_000_000, 0), "318857-05-20 17:46:40");
        // chrono's own upper edge (year 10000) and a negative value far before it.
        assert_eq!(timestamp(253_402_300_800, 0), "10000-01-01_00-00-00");
        assert_eq!(display_time(-10_000_000_000_000, 0), "-314918-08-13 06:13:20");
        // The input extremes the old code accepted (offset 0, so no shift overflow).
        assert_eq!(display_time(i64::MAX, 0), "292277026596-12-04 15:30:07");
        assert_eq!(display_time(i64::MIN, 0), "-292277022657-01-27 08:29:52");
        // Only an overflowing `unix + offset_secs` shift (old code wrapped it to garbage) reads as
        // the epoch; the separate overflow guard is kept.
        assert_eq!(civil(i64::MAX, 3600), (1970, 1, 1, 0, 0, 0));
        assert_eq!(civil(i64::MIN, -3600), (1970, 1, 1, 0, 0, 0));
    }

    #[test]
    fn names_and_stems() {
        assert_eq!(auto_save_name("My Film", 0, 0), "My Film-1970-01-01_00-00-00-0.fcproj");
        assert_eq!(file_stem("a/b:c"), "a_b_c");
        assert_eq!(file_stem("  "), "Untitled");
        assert_eq!(auto_save_dir(Path::new("/x/y/p.fcproj")), Path::new("/x/y/Auto-Save"));
    }

    #[test]
    fn rotation_survives_the_clock_going_back_at_the_end_of_dst() {
        let d = std::env::temp_dir().join(format!("filmcraft-rotate-dst-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        let t0 = 1_792_900_000;
        // 02:30 at +02:00, then 40 minutes later the clock reads 02:10 at +01:00.
        let old = write_auto_save(&d, "Cut", t0, 7200, b"old", 1).unwrap();
        let new = write_auto_save(&d, "Cut", t0 + 2400, 3600, b"new", 1).unwrap();
        assert!(new.exists(), "the newest auto-save was deleted by rotation");
        assert!(!old.exists(), "the oldest auto-save should be rotated out");
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn repeated_wall_clock_hour_does_not_overwrite_earlier_saves() {
        let d = std::env::temp_dir().join(format!("filmcraft-rotate-dst2-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        let t0 = 1_792_900_000;
        // The same wall-clock second, one hour apart (+02:00 then +01:00).
        let a = write_auto_save(&d, "Cut", t0, 7200, b"first", 5).unwrap();
        let b = write_auto_save(&d, "Cut", t0 + 3600, 3600, b"second", 5).unwrap();
        assert_ne!(a, b);
        assert_eq!(fs::read(&a).unwrap(), b"first");
        assert_eq!(fs::read(&b).unwrap(), b"second");
        assert_eq!(list_auto_saves(&d, "Cut"), vec![a, b]);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn same_second_preserves_both_saves() {
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let d = std::env::temp_dir().join(format!("filmcraft-same-second-{}-{nonce}", std::process::id()));
        let timestamp = 1_790_000_000;
        let first = write_auto_save(&d, "Cut", timestamp, 0, b"first", 5).unwrap();
        let second = write_auto_save(&d, "Cut", timestamp, 0, b"second", 5).unwrap();
        assert_ne!(first, second);
        assert_eq!(fs::read(&first).unwrap(), b"first");
        assert_eq!(fs::read(&second).unwrap(), b"second");
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn rotation_uses_next_collision_after_base_is_removed() {
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let d = std::env::temp_dir().join(format!("filmcraft-rotate-collision-{}-{nonce}", std::process::id()));
        let unix = 1_790_000_000;
        let base = write_auto_save(&d, "Cut", unix, 0, b"base", 1).unwrap();
        let first_collision = write_auto_save(&d, "Cut", unix, 0, b"first collision", 1).unwrap();
        assert!(!base.exists());
        assert!(first_collision.exists());
        let second_collision = write_auto_save(&d, "Cut", unix, 0, b"second collision", 1).unwrap();
        assert!(second_collision.ends_with(format!("Cut-{}-{unix}-collision-2.fcproj", timestamp(unix, 0))));
        assert!(second_collision.exists());
        assert_eq!(fs::read(&second_collision).unwrap(), b"second collision");
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_save_after_rotation_freed_a_lower_collision_is_kept_as_the_newest() {
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let d = std::env::temp_dir().join(format!("filmcraft-rotate-freed-collision-{}-{nonce}", std::process::id()));
        let unix = 1_790_000_000;
        for data in [&b"base"[..], b"first collision", b"second collision"] {
            write_auto_save(&d, "Cut", unix, 0, data, 1).unwrap();
        }
        // Rotation has removed the base and collision 1; the next save must not reuse number 1,
        // which would sort before collision 2 and be deleted as the oldest.
        let fourth = write_auto_save(&d, "Cut", unix, 0, b"third collision", 1).unwrap();
        assert!(fourth.ends_with(format!("Cut-{}-{unix}-collision-3.fcproj", timestamp(unix, 0))));
        assert_eq!(fs::read(&fourth).unwrap(), b"third collision");
        assert_eq!(list_auto_saves(&d, "Cut"), vec![fourth]);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn noncanonical_collision_suffix_is_not_rotated() {
        let d = std::env::temp_dir().join(format!("filmcraft-rotate-invalid-collision-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        let invalid = d.join("Cut-2026-09-18_22-13-20-1790000000-collision-01.fcproj");
        fs::write(&invalid, b"keep").unwrap();
        assert!(list_auto_saves(&d, "Cut").is_empty());
        rotate(&d, "Cut", 1).unwrap();
        assert!(invalid.exists());
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn rotation_keeps_newest_and_ignores_other_files() {
        let d = std::env::temp_dir().join(format!("filmcraft-rotate-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        for i in 0..7 {
            write_auto_save(&d, "Cut", 1_790_000_000 + i * 60, 0, b"{}", 5).unwrap();
        }
        // Another project whose name starts with the same prefix, and an unrelated file.
        fs::write(d.join("Cut-Two-2026-01-01_00-00-00.fcproj"), b"{}").unwrap();
        fs::write(d.join("notes.txt"), b"keep").unwrap();
        let left = list_auto_saves(&d, "Cut");
        assert_eq!(left.len(), 5);
        assert!(left[0].to_string_lossy().ends_with(&format!("Cut-{}-1790000120.fcproj", timestamp(1_790_000_120, 0))));
        assert!(left[4].to_string_lossy().ends_with(&format!("Cut-{}-1790000360.fcproj", timestamp(1_790_000_360, 0))));
        assert_eq!(list_auto_saves(&d, "Cut-Two").len(), 1);
        assert!(d.join("notes.txt").exists());
        rotate(&d, "Cut", 2).unwrap();
        assert_eq!(list_auto_saves(&d, "Cut").len(), 2);
        assert_eq!(list_auto_saves(&d, "Cut-Two").len(), 1);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_save_older_than_the_files_on_disk_is_not_rotated_away() {
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let d = std::env::temp_dir().join(format!("filmcraft-rotate-clock-back-{}-{nonce}", std::process::id()));
        // Saves stamped by a clock that ran fast, then the clock is corrected backwards.
        for unix in [2000, 2001, 2002] {
            write_auto_save(&d, "Cut", unix, 0, b"future", 3).unwrap();
        }
        let now = write_auto_save(&d, "Cut", 1000, 0, b"now", 3).unwrap();
        assert!(now.exists(), "the auto-save just written was rotated away");
        assert_eq!(fs::read(&now).unwrap(), b"now");
        assert_eq!(list_auto_saves(&d, "Cut").len(), 3);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn an_undeletable_old_auto_save_does_not_fail_the_save_or_stop_rotation() {
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let d = std::env::temp_dir().join(format!("filmcraft-rotate-undeletable-{}-{nonce}", std::process::id()));
        // The oldest entry cannot be removed with `remove_file` (a non-empty directory stands in
        // for a locked or read-only file).
        let stuck = d.join(auto_save_name("Cut", 1000, 0));
        fs::create_dir_all(&stuck).unwrap();
        fs::write(stuck.join("x"), b"x").unwrap();
        let mut saves = Vec::new();
        for unix in [2000, 2001, 2002] {
            saves.push(write_auto_save(&d, "Cut", unix, 0, b"{}", 1).expect("a written auto-save reported failure"));
        }
        assert!(saves[2].exists());
        assert!(!saves[0].exists() && !saves[1].exists(), "rotation stopped at the undeletable file");
        assert!(stuck.exists());
        fs::remove_dir_all(&d).unwrap();
    }
}
