//! A project opened away from its media uses the file its relative path names (Settings ▸ Media ▸
//! Find media, [`crate::doc_path::absolutize`]). That can be another film's `C0001.mov`: camera
//! names repeat. Such files are compared with the identity the project saved for them, and the user
//! is told of those that are not the ones it was saved with. Nothing is relinked: a file may have
//! been replaced on purpose.
//!
//! Only files taken by their relative path although the project was saved with another place are
//! looked at, so a project in its usual place costs nothing. All reading is on a worker thread,
//! at most 2 MiB of a file.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError, Weak};

use filmcraft_project::{FileStamp, ItemId, MediaClip, MediaIdentity, MediaRef, Project};

use crate::{Services, Session};

/// The paths found to be other files, once the check is done. The worker stops when the session
/// lets go of it, as it does when another project opens.
type Check = Arc<Mutex<Option<BTreeSet<String>>>>;

/// What is known of the open project's files; another project starts anew.
#[derive(Default)]
pub struct OtherMedia {
    /// The files that are not the ones the project was saved with, of those its items use now.
    pub files: Vec<String>,
    /// All that were found, also of items relinked or made offline since (an undo brings them back).
    found: BTreeSet<String>,
    check: Option<Check>,
    /// The project revision `files` was made at.
    revision: u64,
}

impl OtherMedia {
    /// The files are still being compared.
    pub fn checking(&self) -> bool {
        self.check.is_some()
    }

    /// The check is done and [`poll`] has not taken it yet.
    #[cfg(test)]
    pub(crate) fn done(&self) -> bool {
        self.check.as_ref().is_some_and(|c| c.lock().unwrap_or_else(PoisonError::into_inner).is_some())
    }
}

/// What the project saved of the file an item used.
#[derive(PartialEq)]
struct Saved {
    identities: Vec<MediaIdentity>,
    stamp: Option<FileStamp>,
}

/// The media items of `p`, as read from the document at `document`, whose relative path names
/// another place than the absolute one saved beside it, with the file it names. A path the document
/// may not name is not among them. Compares paths only; to call before
/// [`crate::doc_path::absolutize`], which uses up the saved ones.
pub(crate) fn beside(p: &Project, document: Option<&str>) -> BTreeMap<ItemId, String> {
    let Some(document) = document.filter(|d| !d.is_empty() && !cfg!(target_arch = "wasm32")).map(Path::new) else { return BTreeMap::new() };
    let resolve = |path: &str| crate::doc_path::resolve(path, Some(document)).ok();
    p.saved_media_paths
        .iter()
        .filter_map(|(id, saved)| {
            let MediaRef::File { path } = &p.item(*id)?.as_media()?.media else { return None };
            let file = resolve(path)?;
            (resolve(saved.media.as_deref()?).as_ref() != Some(&file)).then_some((*id, file))
        })
        .collect()
}

/// Compare the files that the project just opened took of `beside` with the ones it was saved
/// with, on a worker thread; [`poll`] takes the result.
pub(crate) fn start(s: &mut Session, beside: BTreeMap<ItemId, String>) {
    // by path, so that a file several items use is read once
    let mut suspects: BTreeMap<String, Vec<Saved>> = BTreeMap::new();
    for (id, file) in beside {
        let Some(m) = s.project.item(id).and_then(|i| i.as_media()) else { continue };
        // The last read is newer than the identity where the file changed between sessions.
        let identities: Vec<_> = m.identity.into_iter().chain(m.last_read.as_ref().and_then(|r| r.identity)).collect();
        if used_file(m) != Some(&file) || identities.is_empty() {
            continue;
        }
        let saved = Saved { identities, stamp: m.last_read.as_ref().and_then(|r| r.stamp) };
        let known = suspects.entry(file).or_default();
        if !known.contains(&saved) {
            known.push(saved);
        }
    }
    if suspects.is_empty() {
        return;
    }
    let (check, services) = (Check::default(), s.services.clone());
    let out = Arc::downgrade(&check);
    match std::thread::Builder::new().name("other-media".into()).spawn(move || run(suspects, &*services, &out)) {
        Ok(_) => s.other_media.check = Some(check),
        Err(e) => log::warn!("the project's media files were not compared with the ones it was saved with: {e}"),
    }
}

/// The file `m` reads; none for media made offline.
fn used_file(m: &MediaClip) -> Option<&String> {
    match &m.media {
        MediaRef::File { path } if !m.offline => Some(path),
        _ => None,
    }
}

fn run(suspects: BTreeMap<String, Vec<Saved>>, services: &dyn Services, out: &Weak<Mutex<Option<BTreeSet<String>>>>) {
    let mut others = BTreeSet::new();
    for (path, saved) in suspects {
        if out.strong_count() == 0 {
            return;
        }
        if is_other(&path, &saved, services) {
            others.insert(path);
        }
    }
    if let Some(check) = out.upgrade() {
        *check.lock().unwrap_or_else(PoisonError::into_inner) = Some(others);
    }
}

/// Whether the file at `path` is there and is not one that an item was `saved` with. A file with
/// the size and time of the one last read is taken as its copy without reading it.
fn is_other(path: &str, saved: &[Saved], services: &dyn Services) -> bool {
    let stamp = services.file_stamp(path).ok().flatten();
    let open: Vec<&Saved> = saved.iter().filter(|s| stamp.is_none() || s.stamp != stamp).collect();
    if open.is_empty() {
        return false;
    }
    let Ok(size) = services.file_size(path) else { return false };
    if open.iter().any(|s| s.identities.iter().all(|i| i.size != size)) {
        return true;
    }
    crate::relink::identity_of(services, path).is_ok_and(|now| open.iter().any(|s| !s.identities.contains(&now)))
}

/// Take the result of a finished check, and keep [`OtherMedia::files`] to those in use.
pub(crate) fn poll(s: &mut Session) {
    let landed = s.other_media.check.as_ref().and_then(|c| c.lock().unwrap_or_else(PoisonError::into_inner).take());
    let news = landed.is_some();
    if let Some(found) = landed {
        s.other_media.check = None;
        s.other_media.found = found;
    }
    if s.other_media.found.is_empty() || (!news && s.other_media.revision == s.revision) {
        return;
    }
    let used: BTreeSet<&String> = s.project.items.values().filter_map(|i| used_file(i.as_media()?)).collect();
    let files: Vec<String> = s.other_media.found.iter().filter(|f| used.contains(f)).cloned().collect();
    s.other_media.revision = s.revision;
    s.other_media.files = files;
    let files = &s.other_media.files;
    if news && !files.is_empty() {
        log::warn!("media files beside the project are not the ones it was saved with: {}", files.join(", "));
        let names: Vec<&str> = files.iter().map(|f| file_name(f)).collect();
        let message = format!("{} media file(s) beside this project are not the ones it was saved with: {}", files.len(), names.join(", "));
        s.log.push(crate::panels::Level::Warning, "app", message);
    }
}

/// The name of the file at `path`.
pub fn file_name(path: &str) -> &str {
    Path::new(path).file_name().and_then(|n| n.to_str()).unwrap_or(path)
}
