//! An export that writes several files (numbered stills, MXF OP-Atom) finishes them all in a folder
//! beside its destination and moves them into place at the end. Written in place, a failed or
//! cancelled export over an earlier one left the first new files among the rest of the old ones: a
//! complete-looking set that is neither.
//!
//! A staging folder belongs to whoever holds its [`LOCK`] file locked. One whose lock is free was
//! left by an export that was killed: the next export to the same destination clears it, unless
//! it had begun to move finished files ([`MOVING`]). It may then hold the only copies of new and
//! earlier files alike, so that export is refused until someone has looked at the folder.

use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use rayon::prelude::*;

use super::{ExportError, ExportSettings, Result, image_sequence_path};

/// The file in a staging folder that its export holds locked while it runs.
const LOCK: &str = ".lock";
/// The file that says the files are being moved into place, and in the folder of an export that no
/// longer runs, that some are here and some there: never clear it.
const MOVING: &str = ".moving";
/// The file that says an export failed and left its finished files here for the user: never clear it,
/// and no export has to wait for it.
const KEPT: &str = ".kept";
/// Where the earlier files wait, until every new one is in place.
const OLD: &str = ".old";
/// The file that shows whether files in the folder can be deleted.
const PROBE: &str = ".probe";
/// One export of this program moves its files at a time: two over the same files, by whatever
/// spelling of their names, would take each other's.
static MOVES: Mutex<()> = Mutex::new(());
/// Staging folders one destination may have at once.
const FOLDERS: u32 = 64;

/// The folder an export's files are finished in. Dropped before [`Self::publish`], it is removed
/// with what is in it, so close the files first.
pub(crate) struct StagedFiles {
    dir: PathBuf,
    /// Where the files this export writes end up. Others in the folder, as a file manager's
    /// thumbnails, are not moved.
    files: Mutex<Vec<PathBuf>>,
    lock: Option<File>,
    /// Leave the folder: it holds finished files.
    keep: bool,
}

/// What came of trying to take a staging folder.
enum Taken {
    /// Ours, empty, for as long as the lock is held.
    Mine(File),
    /// Someone else's, or it keeps finished files: try the next one.
    Busy,
    /// It can't be made or locked: none can here, or Windows is just removing this one.
    Unsupported,
    /// Files can be written here but not deleted, so none could be moved out of the folder.
    NoDelete,
    /// Its export stopped while it moved the files into place.
    HalfMoved,
}

impl StagedFiles {
    /// A staging folder for an export to the folder of `settings.path`. `replaced` are the files it
    /// may find there. None when they are
    /// written straight to their places: in-memory output, files that must not exist yet, or a
    /// place where no folder can be made, locked or emptied. A file that exists and can't be
    /// written (read-only, locked) is an error, and so is a folder an earlier export left half moved.
    pub fn reserve(settings: &ExportSettings, replaced: &[String]) -> Result<Option<Self>> {
        if written_in_place(settings) {
            return Ok(None);
        }
        Self::refuse_half_moved(settings)?;
        for file in replaced {
            match OpenOptions::new().write(true).open(file) {
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(ExportError::Io(format!("{file}: {e}"))),
            }
        }
        let mut mine: Option<Self> = None;
        let mut busy = 0;
        for n in 0..FOLDERS {
            let dir = folder(&settings.path, n);
            if mine.is_some() && !dir.exists() {
                continue;
            }
            match take(&dir) {
                // a second one was left by a killed export: dropping it clears it
                Taken::Mine(lock) if mine.is_some() => drop(Self { dir, files: Mutex::default(), lock: Some(lock), keep: false }),
                Taken::Mine(lock) => mine = Some(Self { dir, files: Mutex::default(), lock: Some(lock), keep: false }),
                Taken::Busy => busy += 1,
                Taken::Unsupported => {}
                Taken::NoDelete => return Ok(None),
                Taken::HalfMoved => return Err(half_moved(settings, &dir)),
            }
        }
        if mine.is_none() && busy == FOLDERS {
            return Err(ExportError::Io(format!("{}: too many unfinished exports beside it ({})", settings.path, folder(&settings.path, 0).display())));
        }
        Ok(mine)
    }

    /// An error when an earlier export to `settings.path` stopped while it moved its files, also when
    /// none of them is at its place just now.
    pub fn refuse_half_moved(settings: &ExportSettings) -> Result<()> {
        if written_in_place(settings) {
            return Ok(());
        }
        let stopped = |dir: &PathBuf| {
            let moving = || dir.join(MOVING).exists();
            moving()
                && match open_lock(&dir.join(LOCK), false) {
                    Ok(lock) => lock.try_lock().is_ok() && still_there(&lock, &dir.join(LOCK)) && moving(),
                    Err(e) => e.kind() == std::io::ErrorKind::NotFound && moving(),
                }
        };
        match (0..FOLDERS).map(|n| folder(&settings.path, n)).find(stopped) {
            Some(dir) => Err(half_moved(settings, &dir)),
            None => Ok(()),
        }
    }

    /// Where `file` is written until [`Self::publish`] moves it: it moves what was
    /// asked for here.
    pub fn path(&self, file: &str) -> String {
        self.files.lock().unwrap_or_else(PoisonError::into_inner).push(PathBuf::from(file));
        self.staged(Path::new(file)).to_string_lossy().into_owned()
    }

    fn staged(&self, file: &Path) -> PathBuf {
        self.dir.join(file.file_name().unwrap_or_default())
    }

    /// Every file is complete and closed: move them into place, over earlier ones. When one can't
    /// be moved, the earlier files all go back and the finished ones stay in the folder.
    pub fn publish(self) -> Result<()> {
        self.publish_with(&|how, from, to| match how {
            How::Move => std::fs::rename(from, to),
            How::Copy => std::fs::copy(from, to).map(|_| ()),
        })
    }

    /// Everything that can fail before the first file is moved. From here on the folder is cleared
    /// by nobody but its own export.
    /// Returns where the finished files go.
    fn begin_moving(&mut self) -> std::io::Result<Vec<PathBuf>> {
        self.keep = true;
        let mut files = std::mem::take(&mut *self.files.lock().unwrap_or_else(PoisonError::into_inner));
        files.sort();
        files.dedup();
        // on the disk before the earlier ones go; together, as one by one takes ten times as long
        files.par_iter().try_for_each(|file| sync(&OpenOptions::new().write(true).open(self.staged(file))?))?;
        std::fs::create_dir(self.dir.join(OLD))?;
        sync(&File::create(self.dir.join(MOVING))?)?;
        Ok(files)
    }

    fn publish_with(mut self, put: &Put<'_>) -> Result<()> {
        let files = self.begin_moving().map_err(|e| {
            let _ = std::fs::remove_file(self.dir.join(MOVING));
            ExportError::Io(format!("{e} (the earlier files are unchanged; the finished ones are in {})", self.dir.display()))
        })?;
        let _moves = MOVES.lock().unwrap_or_else(PoisonError::into_inner);
        let mut replaced = Vec::with_capacity(files.len());
        let failed = files.iter().find_map(|file| self.replace(file, put, &mut replaced).err().map(|e| format!("{}: {e}", file.display())));
        let Some(why) = failed else {
            self.keep = false;
            return Ok(());
        };
        let (mut lost, mut stuck) = (0, false);
        for (file, was) in replaced.into_iter().rev() {
            let failed = self.put_back(file, was, put).is_err();
            stuck |= failed;
            // a new file that stays where it is costs none of the earlier ones
            lost += usize::from(failed && was != Was::Nothing);
        }
        if !stuck {
            // all are where they were: the next export need not wait for anyone to look
            let _ = std::fs::rename(self.dir.join(MOVING), self.dir.join(KEPT));
        }
        let dir = self.dir.display();
        Err(ExportError::Io(match lost {
            0 => format!("{why} (the earlier files are unchanged; the finished ones are in {dir})"),
            n => format!("{why} (the finished files are in {dir}, and {n} of the earlier ones, which could not be put back, in {OLD} there)"),
        }))
    }

    /// Put the finished `file` in its place, keeping the earlier one in [`OLD`]. What has been done
    /// is noted in `replaced` before the place is touched.
    fn replace<'a>(&self, file: &'a Path, put: &Put<'_>, replaced: &mut Vec<(&'a Path, Was)>) -> std::io::Result<()> {
        let (staged, old) = (self.staged(file), self.dir.join(OLD).join(file.file_name().unwrap_or_default()));
        let earlier = match std::fs::symlink_metadata(file) {
            Ok(m) => Some(m),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        if earlier.as_ref().is_some_and(|m| m.is_dir()) {
            // made since the export began, and not for it to replace
            return Err(std::io::Error::other("a folder has this name"));
        }
        let Some(earlier) = earlier else {
            put(How::Move, &staged, file)?;
            replaced.push((file, Was::Nothing));
            return Ok(());
        };
        if !earlier.file_type().is_symlink() && put(How::Move, file, &old).is_ok() {
            replaced.push((file, Was::Moved));
            return put(How::Move, &staged, file);
        }
        // A link is written through, and a file another program holds open can be written but not
        // moved on Windows: those get the bytes, as an export written in place did.
        put(How::Copy, file, &old)?;
        let mut from = File::open(&staged)?;
        // not to be put back when it can't even be opened: it is as it was
        let mut place = OpenOptions::new().write(true).open(file)?;
        replaced.push((file, Was::Copied));
        place.set_len(0)?;
        std::io::copy(&mut from, &mut place).map(|_| ())
    }

    /// Undo [`Self::replace`], leaving the finished file in the folder.
    fn put_back(&self, file: &Path, was: Was, put: &Put<'_>) -> std::io::Result<()> {
        let (staged, old) = (self.staged(file), self.dir.join(OLD).join(file.file_name().unwrap_or_default()));
        if was == Was::Copied {
            return put(How::Copy, &old, file);
        }
        // the finished file is not there when it was its own move that failed
        if !staged.exists() {
            put(How::Move, file, &staged)?;
        }
        if was == Was::Moved { put(How::Move, &old, file) } else { Ok(()) }
    }
}

/// The numbered stills of an image sequence of `count` frames to `path` that exist already. The
/// folder is read once: a long export would ask for millions of names.
pub(crate) fn earlier_stills(path: &str, count: u64) -> Vec<String> {
    let p = Path::new(path);
    let first = image_sequence_path(path, 0, count);
    let lower = |s: &std::ffi::OsStr| s.to_string_lossy().to_lowercase();
    let (first, stem) = (lower(Path::new(&first).file_name().unwrap_or_default()), lower(p.file_stem().unwrap_or_default()));
    let Some(numbered) = first.strip_prefix(&stem) else { return Vec::new() };
    let (zeros, end) = numbered.split_at(numbered.find('.').unwrap_or(numbered.len()));
    let parent = p.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let Ok(entries) = std::fs::read_dir(parent) else { return Vec::new() };
    entries
        .flatten()
        .filter_map(|e| {
            let name = lower(&e.file_name());
            let number = name.strip_prefix(&stem)?.strip_suffix(end)?;
            let index = (number.len() == zeros.len() && number.bytes().all(|b| b.is_ascii_digit())).then(|| number.parse::<u64>().ok())??;
            (index < count).then(|| image_sequence_path(path, index, count))
        })
        .collect()
}

/// Whether an export writes its files straight to their places: in-memory output, files that must
/// not exist yet, or a name this folder keeps for itself. A sequence's stills are numbered, so none
/// of them has such a name.
fn written_in_place(settings: &ExportSettings) -> bool {
    let name = Path::new(&settings.path).file_name().unwrap_or_default().to_string_lossy().to_lowercase();
    cfg!(target_arch = "wasm32")
        || settings.sink.is_some()
        || settings.output_file.is_some()
        || settings.exclusive_output
        || !settings.format.is_image_sequence() && [LOCK, MOVING, KEPT, OLD, PROBE].contains(&&*name)
}

fn half_moved(settings: &ExportSettings, dir: &Path) -> ExportError {
    ExportError::Io(format!(
        "{}: an earlier export stopped while it put its files in place. Finished files, and in {OLD} the ones they replace, may be only in {}: take what you need, delete that folder and export again",
        settings.path,
        dir.display()
    ))
}

/// How a file gets to another path.
enum How {
    Move,
    Copy,
}

type Put<'a> = dyn Fn(How, &Path, &Path) -> std::io::Result<()> + 'a;

/// What was at a file's place before the export.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Was {
    Nothing,
    /// A file, now in [`OLD`].
    Moved,
    /// A file whose bytes were copied to [`OLD`] and which was then written over.
    Copied,
}

/// Staging folder `n` of the export to `path`: the start of its name to recognise it by, and a hash
/// of the whole name (FNV-1a), so that no two destinations share a folder.
fn folder(path: &str, n: u32) -> PathBuf {
    let path = Path::new(path);
    let mut name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    if cfg!(any(windows, target_os = "macos")) {
        // the same file there
        name = name.to_lowercase();
    }
    let hash = name.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
    let start: String = path.file_stem().unwrap_or_default().to_string_lossy().chars().take(24).collect();
    path.with_file_name(format!(".{start}-{hash:016x}.part{n}"))
}

/// Take the staging folder `dir`: a new one, or one an export that was killed left, emptied.
fn take(dir: &Path) -> Taken {
    let new = match std::fs::create_dir(dir) {
        Ok(()) => true,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => false,
        Err(_) => return Taken::Unsupported,
    };
    match open_lock(&dir.join(LOCK), new) {
        Ok(lock) => own(dir, lock),
        Err(_) if dir.join(MOVING).exists() => Taken::HalfMoved,
        Err(_) => {
            // left between its making and its lock's, or nearly removed: only an empty one goes
            let _ = std::fs::remove_dir(dir);
            Taken::Busy
        }
    }
}

/// Lock the opened lock file of `dir` and empty the folder. Whoever gets the lock has the folder,
/// also when another export made it.
fn own(dir: &Path, lock: File) -> Taken {
    match lock.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Taken::Busy,
        Err(TryLockError::Error(_)) => {
            drop(lock);
            let _ = std::fs::remove_file(dir.join(LOCK));
            let _ = std::fs::remove_dir(dir);
            return Taken::Unsupported;
        }
    }
    // the folder may have been removed, or made anew, between the opening and the lock
    if !still_there(&lock, &dir.join(LOCK)) {
        return Taken::Busy;
    }
    match dir.join(MOVING).try_exists() {
        Ok(false) => {}
        Ok(true) => return Taken::HalfMoved,
        Err(_) => return Taken::Busy,
    }
    if !matches!(dir.join(KEPT).try_exists(), Ok(false)) {
        return Taken::Busy;
    }
    // One name for the probe, so that it is left once at most where it can't be deleted.
    let probe = dir.join(PROBE);
    if File::create(&probe).is_ok() && std::fs::remove_file(&probe).is_err() {
        drop(lock);
        let _ = std::fs::remove_file(dir.join(LOCK));
        return Taken::NoDelete;
    }
    if empty(dir).is_err() {
        return Taken::Busy;
    }
    Taken::Mine(lock)
}

/// Have the file on the disk, where the filesystem can: macOS SMB shares write and rename files but
/// return `ENOTSUP` for this. Any other error, a full disk for one, is an error.
fn sync(file: &File) -> std::io::Result<()> {
    match file.sync_all() {
        Err(e) if sync_unsupported(&e) => Ok(()),
        done => done,
    }
}

fn sync_unsupported(e: &std::io::Error) -> bool {
    // macOS gives its ENOTSUP no kind of its own
    e.kind() == std::io::ErrorKind::Unsupported || (cfg!(target_os = "macos") && e.raw_os_error() == Some(45))
}

/// Open a lock file. On Windows nobody can delete it while it is open here.
fn open_lock(path: &Path, new: bool) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(new);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const READ_AND_WRITE: u32 = 1 | 2;
        options.share_mode(READ_AND_WRITE);
    }
    options.open(path)
}

/// Whether `path` is still the file `lock` is open on.
#[cfg(unix)]
fn still_there(lock: &File, path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    matches!((lock.metadata(), std::fs::metadata(path)), (Ok(a), Ok(b)) if (a.dev(), a.ino()) == (b.dev(), b.ino()))
}

/// Whether `path` is still the file `lock` is open on: nobody can have deleted it ([`open_lock`]).
#[cfg(not(unix))]
fn still_there(_: &File, path: &Path) -> bool {
    path.exists()
}

/// Remove everything in `dir` but its lock file, as far as it goes. [`MOVING`] is the first: a folder
/// half emptied is one to clear, not one to look at.
fn empty(dir: &Path) -> std::io::Result<()> {
    let _ = std::fs::remove_file(dir.join(MOVING));
    let mut done = Ok(());
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_name() == LOCK {
            continue;
        }
        done = done.and(if entry.file_type()?.is_dir() { std::fs::remove_dir_all(entry.path()) } else { std::fs::remove_file(entry.path()) });
    }
    done
}

impl Drop for StagedFiles {
    fn drop(&mut self) {
        if self.keep {
            // said while the lock is held: another export may have it the moment it is free
            if !self.dir.join(MOVING).exists() && !self.dir.join(KEPT).exists() {
                let _ = File::create(self.dir.join(KEPT));
            }
            self.lock = None;
            let _ = std::fs::remove_file(self.dir.join(LOCK));
            return;
        }
        if empty(&self.dir).is_err() {
            // something in it is in use: with its lock file, now free, the next export clears it
            return;
        }
        // Windows deletes no open file; there another export may take the folder over right here
        if cfg!(windows) {
            self.lock = None;
        }
        if std::fs::remove_file(self.dir.join(LOCK)).is_ok() {
            let _ = std::fs::remove_dir(&self.dir);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::tests::{project, tmp};
    use crate::{Format, Progress, export, opatom_audio_paths};
    use filmcraft_time::{FrameRate, TICKS_PER_SECOND, Tick, TimeRange};

    /// An empty folder of this test's own.
    fn folder_of(name: &str) -> PathBuf {
        let dir = PathBuf::from(tmp(name));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Every file of `dir`, by name; a folder in it counts as an empty file.
    fn files(dir: &Path) -> BTreeMap<String, Vec<u8>> {
        std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap())
            .map(|e| (e.file_name().to_string_lossy().into_owned(), std::fs::read(e.path()).unwrap_or_default()))
            .collect()
    }

    fn settings(format: Format, path: &Path) -> ExportSettings {
        ExportSettings { format, path: path.to_string_lossy().into_owned(), frame_rate: Some(FrameRate::new(60, 1)), ..Default::default() }
    }

    /// Run an export of `project` that is cancelled while it renders, some frames in.
    fn cancelled_part_way(s: &ExportSettings) {
        use std::sync::atomic::Ordering;
        let (p, seq, m) = project();
        let progress = Progress::default();
        let sources = |item| {
            if progress.done.load(Ordering::Relaxed) >= 16 {
                progress.cancel.store(true, Ordering::Relaxed);
            }
            filmcraft_render::SourceProvider::source(&m, item)
        };
        let r = export(&p, seq, s, &sources, &progress);
        assert!(matches!(r, Err(ExportError::Cancelled)), "{r:?}");
    }

    /// An export over earlier stills that is cancelled part way leaves every one of them as it was;
    /// one that ends replaces them all. Neither leaves anything else behind.
    #[test]
    fn a_cancelled_image_sequence_leaves_the_earlier_stills() {
        let (p, seq, m) = project();
        let dir = folder_of("staged-stills");
        let s = settings(Format::PngSequence, &dir.join("shot.png"));
        let old: BTreeMap<_, _> = (0..60)
            .map(|i| (Path::new(&crate::pcm::image_sequence_path(&s.path, i, 60)).file_name().unwrap().to_string_lossy().into_owned(), b"old".to_vec()))
            .collect();
        for (name, data) in &old {
            std::fs::write(dir.join(name), data).unwrap();
        }
        cancelled_part_way(&s);
        assert!(files(&dir) == old, "{:?}", files(&dir).iter().map(|(n, d)| (n.clone(), d.len())).collect::<Vec<_>>());

        export(&p, seq, &s, &m, &Progress::default()).unwrap();
        let new = files(&dir);
        assert!(new.keys().eq(old.keys()), "{:?}", new.keys());
        assert!(new.values().all(|d| d.starts_with(b"\x89PNG")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The three files of an OP-Atom export belong together: a cancelled one leaves the earlier
    /// three, or none where there were none.
    #[test]
    fn a_cancelled_op_atom_export_leaves_the_earlier_files() {
        let (p, seq, m) = project();
        let dir = folder_of("staged-atom");
        let s = settings(Format::MxfOpAtom, &dir.join("clip.mxf"));
        cancelled_part_way(&s);
        assert!(files(&dir).is_empty(), "{:?}", files(&dir).keys());

        let half = ExportSettings { range: Some(TimeRange::new(Tick::ZERO, Tick(TICKS_PER_SECOND / 2))), ..s.clone() };
        let report = export(&p, seq, &half, &m, &Progress::default()).unwrap();
        assert_eq!(report.extra_files, opatom_audio_paths(&s.path, 2));
        let old = files(&dir);
        assert_eq!(old.keys().collect::<Vec<_>>(), ["clip.mxf", "clip_A1.mxf", "clip_A2.mxf"]);
        assert_eq!(report.bytes, old.values().map(|d| d.len() as u64).sum::<u64>());

        cancelled_part_way(&s);
        assert!(files(&dir) == old, "{:?}", files(&dir).iter().map(|(n, d)| (n.clone(), d.len())).collect::<Vec<_>>());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A still another program holds open is written through, as before; one that can't be written
    /// stops the export before anything is rendered or changed.
    #[test]
    fn earlier_files_that_cannot_be_replaced() {
        let dir = folder_of("staged-held");
        let s = settings(Format::PngSequence, &dir.join("a.png"));
        let (a, b) = (dir.join("a0.png"), dir.join("a1.png"));
        std::fs::write(&a, b"old").unwrap();
        std::fs::write(&b, b"old").unwrap();
        let names = || [&a, &b].map(|p| p.to_string_lossy().into_owned()).to_vec();
        let write = |staged: &StagedFiles| {
            for name in names() {
                std::fs::write(staged.path(&name), b"new").unwrap();
            }
        };
        #[cfg(windows)]
        let held = {
            use std::os::windows::fs::OpenOptionsExt;
            // readers and writers may open it too, but it can't be deleted or replaced
            OpenOptions::new().read(true).share_mode(3).open(&b).unwrap()
        };
        let staged = StagedFiles::reserve(&s, &names()).unwrap().unwrap();
        write(&staged);
        staged.publish().unwrap();
        #[cfg(windows)]
        drop(held);
        let new = BTreeMap::from([("a0.png".to_string(), b"new".to_vec()), ("a1.png".to_string(), b"new".to_vec())]);
        assert_eq!(files(&dir), new);

        let mut locked = std::fs::metadata(&b).unwrap().permissions();
        locked.set_readonly(true);
        std::fs::set_permissions(&b, locked.clone()).unwrap();
        // root writes read-only files: nothing to refuse there
        if OpenOptions::new().write(true).open(&b).is_err() {
            assert!(matches!(StagedFiles::reserve(&s, &names()), Err(ExportError::Io(e)) if e.contains("a1.png")));
        }
        assert_eq!(files(&dir), new);
        #[expect(clippy::permissions_set_readonly_false, reason = "a scratch file, about to be deleted")]
        locked.set_readonly(false);
        std::fs::set_permissions(&b, locked).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An OP-Atom export over a file that can't be written is refused before it reads any media.
    #[test]
    fn an_op_atom_export_is_refused_before_it_renders() {
        let (p, seq, _) = project();
        let dir = folder_of("staged-refused");
        let s = settings(Format::MxfOpAtom, &dir.join("clip.mxf"));
        // a folder has the name of the second audio file
        std::fs::create_dir(&opatom_audio_paths(&s.path, 2)[1]).unwrap();
        let no_media = |_| panic!("the export read media");
        let r = export(&p, seq, &s, &no_media, &Progress::default());
        assert!(matches!(&r, Err(ExportError::Io(e)) if e.contains("clip_A2.mxf")), "{r:?}");
        assert_eq!(files(&dir).keys().collect::<Vec<_>>(), ["clip_A2.mxf"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Where no folder can be made the files are written in place.
    #[test]
    fn without_a_folder_files_are_written_in_place() {
        let dir = folder_of("staged-nowhere");
        let s = settings(Format::PngSequence, &dir.join("missing").join("a.png"));
        assert!(StagedFiles::reserve(&s, &[]).unwrap().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The real export, over stills an export that was killed left half moved: refused before it
    /// renders or replaces anything.
    #[test]
    fn a_half_moved_sequence_is_not_exported_over() {
        let (p, seq, _) = project();
        let dir = folder_of("staged-half-moved");
        let s = settings(Format::PngSequence, &dir.join("a.png"));
        let still = crate::pcm::image_sequence_path(&s.path, 0, 1);
        std::fs::write(&still, b"old").unwrap();
        let mut staged = StagedFiles::reserve(&s, &[]).unwrap().unwrap();
        staged.begin_moving().unwrap();
        std::fs::write(staged.dir.join(OLD).join("a1.png"), b"the only copy").unwrap();
        let left = kill(staged);
        let one = ExportSettings { range: Some(TimeRange::new(Tick::ZERO, FrameRate::new(60, 1).tick_of(1))), ..s };
        let r = export(&p, seq, &one, &|_| panic!("the export read media"), &Progress::default());
        assert!(matches!(&r, Err(ExportError::Io(e)) if e.contains(&*left.to_string_lossy())), "{r:?}");
        assert_eq!(std::fs::read(&still).unwrap(), b"old");
        assert_eq!(std::fs::read(left.join(OLD).join("a1.png")).unwrap(), b"the only copy");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// When the files can't be made ready to move, nothing has been touched and the message says so.
    #[test]
    fn a_folder_that_cannot_begin_leaves_the_earlier_files() {
        let dir = folder_of("staged-no-marker");
        let s = settings(Format::PngSequence, &dir.join("a.png"));
        std::fs::write(dir.join("a0.png"), b"old").unwrap();
        let staged = StagedFiles::reserve(&s, &[]).unwrap().unwrap();
        std::fs::write(staged.path(&dir.join("a0.png").to_string_lossy()), b"new").unwrap();
        // a folder has the marker's name
        std::fs::create_dir(staged.dir.join(MOVING)).unwrap();
        let kept = staged.dir.clone();
        let Err(ExportError::Io(why)) = staged.publish() else { panic!("published") };
        assert!(why.contains("the earlier files are unchanged") && why.contains(&*kept.to_string_lossy()), "{why}");
        assert_eq!(std::fs::read(dir.join("a0.png")).unwrap(), b"old");
        assert_eq!(std::fs::read(kept.join("a0.png")).unwrap(), b"new");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_a_sync_the_disk_does_not_know_is_ignored() {
        use std::io::{Error, ErrorKind};
        assert!(sync_unsupported(&ErrorKind::Unsupported.into()));
        assert!(!sync_unsupported(&ErrorKind::StorageFull.into()));
        assert_eq!(sync_unsupported(&Error::from_raw_os_error(45)), cfg!(target_os = "macos"));
    }

    /// Where files can be written but not deleted they are written in place, and exports do not
    /// leave a folder each.
    #[cfg(windows)]
    #[test]
    fn where_nothing_can_be_deleted_files_are_written_in_place() {
        let dir = folder_of("staged-no-delete");
        let s = settings(Format::PngSequence, &dir.join("a.png"));
        let icacls = |args: &[&str]| assert!(std::process::Command::new("icacls").arg(&dir).args(args).output().unwrap().status.success());
        icacls(&["/deny", "*S-1-1-0:(OI)(CI)(DE,DC)"]);
        let left: Vec<_> = (0..3)
            .map(|_| {
                let written_in_place = StagedFiles::reserve(&s, &[]).unwrap().is_none();
                (written_in_place, folders(&dir).len())
            })
            .collect();
        icacls(&["/remove:d", "*S-1-1-0"]);
        assert_eq!(left, [(true, 1); 3]);
        // and once it can, that folder is used and cleared
        drop(StagedFiles::reserve(&s, &[]).unwrap().unwrap());
        assert_eq!(folders(&dir), Vec::<PathBuf>::new());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Only the stills that exist are looked at, however many the export would write.
    #[test]
    fn earlier_stills_are_found_in_the_folder() {
        let dir = folder_of("staged-earlier");
        let path = dir.join("Shot.v2.png").to_string_lossy().into_owned();
        assert!(earlier_stills(&path, 600_000_000).is_empty());
        for f in
            ["Shot.v2000.png", "Shot.v2011.png", "shot.v2012.PNG", "Shot.v2000000007.png", "Shot.v2000.tif", "Shot.v20x1.png", "Shot.v2.png", "Other000.png"]
        {
            std::fs::write(dir.join(f), b"").unwrap();
        }
        let found = |count| {
            let mut v = earlier_stills(&path, count);
            v.sort();
            v
        };
        let still = |i, count| image_sequence_path(&path, i, count);
        assert_eq!(found(12), [still(0, 12), still(11, 12)]);
        assert_eq!(found(13), [still(0, 13), still(11, 13), still(12, 13)]);
        assert_eq!(found(600_000_000), [still(7, 600_000_000)]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A file someone else puts into the folder is not moved, nor does it stop the export; while it
    /// is in use the folder stays, for the next export to clear.
    #[test]
    fn a_foreign_file_in_the_folder_is_not_moved() {
        let dir = folder_of("staged-foreign");
        let s = settings(Format::PngSequence, &dir.join("a.png"));
        std::fs::write(dir.join("a0.png"), b"old").unwrap();
        std::fs::write(dir.join("Thumbs.db"), b"mine").unwrap();
        let staged = StagedFiles::reserve(&s, &[]).unwrap().unwrap();
        std::fs::write(staged.path(&dir.join("a0.png").to_string_lossy()), b"new").unwrap();
        let foreign = staged.dir.join("Thumbs.db");
        std::fs::write(&foreign, b"thumbnails").unwrap();
        #[cfg(windows)]
        let held = {
            use std::os::windows::fs::OpenOptionsExt;
            OpenOptions::new().read(true).share_mode(0).open(&foreign).unwrap()
        };
        let folder = staged.dir.clone();
        staged.publish().unwrap();
        assert_eq!(std::fs::read(dir.join("a0.png")).unwrap(), b"new");
        assert_eq!(std::fs::read(dir.join("Thumbs.db")).unwrap(), b"mine");
        assert!(!folder.join(MOVING).exists() && !folder.join(OLD).exists());
        #[cfg(windows)]
        {
            assert!(folder.exists());
            drop(held);
            drop(StagedFiles::reserve(&s, &[]).unwrap().unwrap());
        }
        assert_eq!(folders(&dir), Vec::<PathBuf>::new());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A one-frame export of `format` to `dir`.
    fn one_frame(format: Format, path: &Path) -> ExportSettings {
        ExportSettings { range: Some(TimeRange::new(Tick::ZERO, FrameRate::new(60, 1).tick_of(1))), ..settings(format, path) }
    }

    /// A half moved set is found when its only still waits in the folder, and behind a folder that
    /// can't be used.
    #[test]
    fn a_half_moved_set_is_found_wherever_it_is() {
        let (p, seq, _) = project();
        let dir = folder_of("staged-half-hidden");
        let s = one_frame(Format::PngSequence, &dir.join("a.png"));
        let first = StagedFiles::reserve(&s, &[]).unwrap().unwrap();
        let mut second = StagedFiles::reserve(&s, &[]).unwrap().unwrap();
        second.begin_moving().unwrap();
        // nobody is refused while that export runs
        StagedFiles::refuse_half_moved(&s).unwrap();
        let left = kill(second);
        let refused = |r: Result<()>| assert!(matches!(&r, Err(ExportError::Io(e)) if e.contains(&*left.to_string_lossy())), "{r:?}");
        refused(export(&p, seq, &s, &|_| panic!("the export read media"), &Progress::default()).map(drop));
        drop(first);
        #[cfg(windows)]
        {
            let unusable = folder(&s.path, 0);
            std::fs::create_dir(&unusable).unwrap();
            let icacls = |args: &[&str]| assert!(std::process::Command::new("icacls").arg(&unusable).args(args).output().unwrap().status.success());
            icacls(&["/deny", "*S-1-1-0:(OI)(CI)(DE,DC)"]);
            let r = StagedFiles::reserve(&s, &[]).map(drop);
            icacls(&["/remove:d", "*S-1-1-0"]);
            refused(r);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Cancelled while its last frames render, an export leaves the earlier files.
    #[test]
    fn a_cancel_during_the_last_frames_keeps_the_earlier_files() {
        use std::sync::atomic::Ordering;
        let (p, seq, m) = project();
        for (format, name) in [(Format::PngSequence, "a.png"), (Format::MxfOpAtom, "a.mxf")] {
            let dir = folder_of("staged-last-cancel");
            let s = one_frame(format, &dir.join(name));
            export(&p, seq, &s, &m, &Progress::default()).unwrap();
            for f in files(&dir).keys() {
                std::fs::write(dir.join(f), b"old").unwrap();
            }
            let old = files(&dir);
            let progress = Progress::default();
            let sources = |item| {
                progress.cancel.store(true, Ordering::Relaxed);
                filmcraft_render::SourceProvider::source(&m, item)
            };
            let r = export(&p, seq, &s, &sources, &progress);
            assert!(matches!(r, Err(ExportError::Cancelled)), "{format:?}: {r:?}");
            assert_eq!(files(&dir), old, "{format:?}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// A folder someone makes at a file's place during the render is not an earlier file.
    #[test]
    fn a_folder_at_a_files_place_is_kept() {
        let dir = folder_of("staged-folder");
        let s = settings(Format::PngSequence, &dir.join("a.png"));
        std::fs::write(dir.join("a0.png"), b"old").unwrap();
        let staged = StagedFiles::reserve(&s, &[]).unwrap().unwrap();
        for f in ["a0.png", "a1.png"] {
            std::fs::write(staged.path(&dir.join(f).to_string_lossy()), b"new").unwrap();
        }
        std::fs::create_dir(dir.join("a1.png")).unwrap();
        std::fs::write(dir.join("a1.png").join("mine"), b"mine").unwrap();
        let Err(ExportError::Io(why)) = staged.publish() else { panic!("published") };
        assert!(why.contains("a1.png: a folder has this name"), "{why}");
        assert_eq!(std::fs::read(dir.join("a1.png").join("mine")).unwrap(), b"mine");
        assert_eq!(std::fs::read(dir.join("a0.png")).unwrap(), b"old");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Finished files a failed export leaves are not cleared by one that gets the lock just as it
    /// is let go, before its file is removed.
    #[test]
    fn a_kept_folder_is_taken_by_nobody() {
        let dir = folder_of("staged-kept");
        let s = settings(Format::PngSequence, &dir.join("a.png"));
        for moved in [true, false] {
            let staged = StagedFiles::reserve(&s, &[]).unwrap().unwrap();
            let kept = staged.dir.clone();
            std::fs::write(staged.path(&dir.join("a0.png").to_string_lossy()), b"new").unwrap();
            if moved {
                assert!(staged.publish_with(&|_, _, _| Err(std::io::Error::other("in use"))).is_err());
            } else {
                // one of its files is gone, so it does not begin
                staged.path(&dir.join("a1.png").to_string_lossy());
                assert!(staged.publish().is_err());
            }
            std::fs::write(kept.join(LOCK), b"").unwrap();
            let next = StagedFiles::reserve(&s, &[]).unwrap().unwrap();
            assert_ne!(next.dir, kept);
            assert_eq!(std::fs::read(kept.join("a0.png")).unwrap(), b"new");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Two exports of this program do not move files at the same time.
    #[test]
    fn exports_move_their_files_one_after_the_other() {
        use std::sync::mpsc::channel;
        use std::time::Duration;
        let dir = folder_of("staged-turns");
        let staged = |name: &str| {
            let staged = StagedFiles::reserve(&settings(Format::PngSequence, &dir.join(name)), &[]).unwrap().unwrap();
            std::fs::write(staged.path(&dir.join("a0.png").to_string_lossy()), name).unwrap();
            staged
        };
        let (one, other) = (staged("one.png"), staged("other.png"));
        let ((begun, has_begun), (moved, has_moved)) = (channel(), channel());
        std::thread::scope(|scope| {
            scope.spawn(move || {
                has_begun.recv().unwrap();
                other
                    .publish_with(&|_, from, to| {
                        let _ = moved.send(());
                        std::fs::rename(from, to)
                    })
                    .unwrap();
            });
            one.publish_with(&|_, from, to| {
                let _ = begun.send(());
                // as long as this one takes, the other has not begun
                assert!(has_moved.recv_timeout(Duration::from_millis(300)).is_err());
                std::fs::rename(from, to)
            })
            .unwrap();
        });
        assert_eq!(std::fs::read(dir.join("a0.png")).unwrap(), b"other.png");
        assert_eq!(folders(&dir), Vec::<PathBuf>::new());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn names_the_folder_and_the_disk_use() {
        let at = |name: &str| StagedFiles::reserve(&settings(Format::MxfOpAtom, &folder_of("staged-names").join(name)), &[]).unwrap();
        assert!(at("a.mxf").is_some());
        for own in [LOCK, MOVING, KEPT, OLD, PROBE, ".Moving"] {
            assert!(at(own).is_none(), "{own} is written in place");
            // its stills are `.moving000.png` and so on
            let stills = settings(Format::PngSequence, &folder_of("staged-names").join(own));
            assert!(StagedFiles::reserve(&stills, &[]).unwrap().is_some(), "{own}");
        }
        let named = |path| folder(path, 0).to_string_lossy().to_lowercase();
        assert_eq!(named("d/Shot.png") == named("d/shot.PNG"), cfg!(any(windows, target_os = "macos")));
        let _ = std::fs::remove_dir_all(folder_of("staged-names"));
    }

    /// The names of the folders in `dir`, in order.
    fn folders(dir: &Path) -> Vec<PathBuf> {
        let mut v: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).filter(|p| p.is_dir()).collect();
        v.sort();
        v
    }

    /// Leave `staged` as a killed process does: its lock is free, nothing is cleaned up.
    fn kill(mut staged: StagedFiles) -> PathBuf {
        staged.lock = None;
        let dir = staged.dir.clone();
        std::mem::forget(staged);
        dir
    }

    /// Folders killed exports left are cleared by the next export to the same name; the folder of
    /// a running one, one without a lock file and one that began to move its files are left alone.
    #[test]
    fn only_an_abandoned_folder_is_cleared() {
        let dir = folder_of("staged-abandoned");
        let s = settings(Format::PngSequence, &dir.join("a.png"));
        let reserve = || StagedFiles::reserve(&s, &[]).unwrap().unwrap();
        let killed: Vec<_> = {
            let all: Vec<_> = (0..4).map(|_| reserve()).collect();
            all.into_iter().map(kill).collect()
        };
        assert_eq!(folders(&dir), killed);
        for d in &killed {
            std::fs::write(d.join("a0.png"), b"half").unwrap();
        }
        // the second one was moving finished files; the third is no staging folder any more
        std::fs::write(killed[1].join(MOVING), b"").unwrap();
        std::fs::remove_file(killed[2].join(LOCK)).unwrap();
        // moved files wait for someone to look at them; nothing is taken or cleared until then
        let Err(ExportError::Io(why)) = StagedFiles::reserve(&s, &[]) else { panic!("exported over a half moved set") };
        assert!(why.contains(&*killed[1].to_string_lossy()), "{why}");
        assert_eq!(std::fs::read(killed[1].join("a0.png")).unwrap(), b"half");
        std::fs::remove_file(killed[1].join(MOVING)).unwrap();
        std::fs::remove_file(killed[1].join(LOCK)).unwrap();
        let first = reserve();
        assert_eq!(first.dir, killed[0]);
        assert_eq!(folders(&dir), killed[..3], "the last one is cleared though the first was free");
        assert!(!killed[0].join("a0.png").exists());
        let second = reserve();
        assert_eq!(second.dir, killed[3]);
        drop((first, second));
        assert_eq!(folders(&dir), killed[1..3]);
        for d in &killed[1..3] {
            assert_eq!(std::fs::read(d.join("a0.png")).unwrap(), b"half");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An export that is killed while it moves its finished files leaves the only copies of the
    /// rest: neither the next export to that name nor one to a name that begins the same clears them.
    #[test]
    fn finished_files_outlive_a_kill_while_they_are_moved() {
        let dir = folder_of("staged-killed");
        let name = |take: &str| dir.join(format!("Documentary about the river, episode one - {take}.png"));
        let s = settings(Format::PngSequence, &name("DAY"));
        let mut staged = StagedFiles::reserve(&s, &[]).unwrap().unwrap();
        std::fs::write(staged.dir.join("DAY007.png"), b"finished").unwrap();
        staged.begin_moving().unwrap();
        let left = kill(staged);
        drop(StagedFiles::reserve(&settings(Format::PngSequence, &name("NIGHT")), &[]).unwrap().unwrap());
        assert!(matches!(StagedFiles::reserve(&s, &[]), Err(ExportError::Io(e)) if e.contains(&*left.to_string_lossy())));
        assert_eq!(std::fs::read(left.join("DAY007.png")).unwrap(), b"finished");
        std::fs::remove_dir_all(&left).unwrap();
        // before they are moved, too, only an export to the very same name clears a folder
        let night = StagedFiles::reserve(&settings(Format::PngSequence, &name("NIGHT")), &[]).unwrap().map(kill).unwrap();
        drop(StagedFiles::reserve(&s, &[]).unwrap());
        assert!(night.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// When one file can't be put in place, the earlier files are all back and the finished ones all
    /// in the folder; when the way back fails as well, the folder has both.
    #[test]
    fn a_failed_move_puts_the_earlier_files_back() {
        let places = ["a0.png", "a1.png", "a2.png", "a3.png", "a4.png"];
        for way_back in [true, false] {
            let dir = folder_of("staged-rollback");
            let s = settings(Format::PngSequence, &dir.join("a.png"));
            // a2 is new
            for f in places.iter().filter(|f| **f != "a2.png") {
                std::fs::write(dir.join(f), format!("old {f}")).unwrap();
            }
            let old = files(&dir);
            let staged = StagedFiles::reserve(&s, &[]).unwrap().unwrap();
            for f in places {
                std::fs::write(staged.path(&dir.join(f).to_string_lossy()), format!("new {f}")).unwrap();
            }
            let kept = staged.dir.clone();
            let failed = std::cell::Cell::new(false);
            let put = |how: How, from: &Path, to: &Path| {
                // a3 can neither be replaced nor written; after that, a1 can't be put back nor a2 taken away
                if to == dir.join("a3.png") && from == kept.join("a3.png")
                    || !way_back && failed.get() && (to == dir.join("a1.png") || from == dir.join("a2.png"))
                {
                    failed.set(true);
                    return Err(std::io::Error::other("in use"));
                }
                match how {
                    How::Move => std::fs::rename(from, to),
                    How::Copy => std::fs::copy(from, to).map(|_| ()),
                }
            };
            let Err(ExportError::Io(why)) = staged.publish_with(&put) else { panic!("published") };
            assert!(why.contains("a3.png: in use") && why.contains(&*kept.to_string_lossy()), "{why}");
            for f in places {
                let at = if f == "a2.png" && !way_back { &dir } else { &kept };
                assert_eq!(std::fs::read_to_string(at.join(f)).unwrap(), format!("new {f}"));
            }
            let mut now = files(&dir);
            now.remove(&*kept.file_name().unwrap().to_string_lossy());
            if way_back {
                assert!(why.contains("the earlier files are unchanged"), "{why}");
                assert_eq!(now, old);
            } else {
                assert!(why.contains("1 of the earlier ones"), "{why}");
                assert_eq!(std::fs::read_to_string(kept.join(OLD).join("a1.png")).unwrap(), "old a1.png");
                now.insert("a1.png".into(), b"old a1.png".to_vec());
                now.remove("a2.png");
                assert_eq!(now, old);
            }
            // the next export leaves that folder alone, and goes on only if nothing is missing
            assert_eq!(StagedFiles::reserve(&s, &[]).is_ok(), way_back);
            assert!(kept.join("a0.png").exists());
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// The same with a still another program locks after the export began (Windows locks what it
    /// opens for reading only).
    #[cfg(windows)]
    #[test]
    fn a_still_locked_during_the_render_changes_nothing() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = folder_of("staged-locked");
        let s = settings(Format::PngSequence, &dir.join("a.png"));
        let places: Vec<_> = (0..4).map(|i| dir.join(format!("a{i}.png"))).collect();
        for f in &places {
            std::fs::write(f, b"old").unwrap();
        }
        let old = files(&dir);
        let staged = StagedFiles::reserve(&s, &[]).unwrap().unwrap();
        for f in &places {
            std::fs::write(staged.path(&f.to_string_lossy()), b"new").unwrap();
        }
        let kept = staged.dir.clone();
        let locked = OpenOptions::new().read(true).share_mode(1).open(&places[2]).unwrap();
        let Err(ExportError::Io(why)) = staged.publish() else { panic!("published") };
        assert!(why.contains("the earlier files are unchanged"), "{why}");
        // the set is whole: the next export need not wait for anyone to look
        assert!(!kept.join(MOVING).exists());
        drop(locked);
        drop(StagedFiles::reserve(&s, &[]).unwrap().unwrap());
        let mut now = files(&dir);
        now.remove(&*kept.file_name().unwrap().to_string_lossy());
        assert_eq!(now, old);
        assert!(places.iter().all(|f| std::fs::read(kept.join(f.file_name().unwrap())).unwrap() == b"new"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Two exports that start together never get one folder, at every point where one can come
    /// between the steps of the other.
    #[test]
    fn no_two_exports_get_one_folder() {
        let dir = folder_of("staged-together");
        let s = settings(Format::PngSequence, &dir.join("a.png"));
        let reserve = || StagedFiles::reserve(&s, &[]).unwrap().unwrap();
        let first = folder(&s.path, 0);
        // one has made the folder but not its lock: the other takes the next, and this one goes on or tries again
        std::fs::create_dir(&first).unwrap();
        let other = reserve();
        assert_ne!(other.dir, first);
        drop(other);
        let _ = std::fs::remove_dir_all(&first);
        // one has made the lock but not locked it: the other gets the folder, and this one must not
        std::fs::create_dir(&first).unwrap();
        let unlocked = open_lock(&first.join(LOCK), true).unwrap();
        let other = reserve();
        assert_eq!(other.dir, first);
        assert!(matches!(own(&first, unlocked), Taken::Busy));
        assert!(first.join(LOCK).exists());
        // one has opened the lock when its owner ends, and the folder is made anew before it locks
        let opened = open_lock(&first.join(LOCK), false).unwrap();
        drop(other);
        let newer = reserve();
        match own(&first, opened) {
            Taken::Mine(_) => assert_ne!(newer.dir, first),
            _ => assert!(newer.dir.join(LOCK).exists()),
        }
        drop(newer);
        // and all at once, some of them over folders killed exports left
        let taken = std::sync::Mutex::new(std::collections::HashSet::new());
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    for i in 0..60 {
                        let staged = reserve();
                        assert!(taken.lock().unwrap().insert(staged.dir.clone()), "two exports in {}", staged.dir.display());
                        std::fs::write(staged.dir.join("a0.png"), b"half").unwrap();
                        assert_eq!(std::fs::read_dir(&staged.dir).unwrap().count(), 2);
                        taken.lock().unwrap().remove(&staged.dir);
                        if i % 3 == 0 {
                            kill(staged);
                        }
                    }
                });
            }
        });
        drop(reserve());
        assert_eq!(folders(&dir), Vec::<PathBuf>::new());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
