//! Media paths stored in a document (a project, a project template, an interchange file) reach
//! the file system only through [`resolve`]: a relative path is taken from the document's folder,
//! and only local files, or files on the network share the document itself is on, are opened (see
//! `craft_docpath`). A refused path is handled like a missing file: the item renders the offline
//! slate and File ▸ Link Media… can reconnect it.
//!
//! Paths the user picks in this session (import, Link Media, file dialogs, the control channel)
//! are not stored-document paths and are followed as given. The media pool tells them apart
//! ([`crate::MediaPool::follow`]): it records the paths of each document it loads, with that
//! document, and forgets a path once the user picks it again.
//!
//! The other direction is `store_with_absolute`, used when a document is written: a path is resolved against
//! the document it came from, then stored relative to the new document's folder when that
//! round-trips, so a project and the media beside it survive moving to another folder, drive,
//! share or machine (#3067). The file also keeps the absolute path of each file it stores
//! relative ([`Project::saved_media_paths`]), and opening falls back to it (`absolutize`), so a
//! project file copied away from its media still finds it (#5568). While neither path names a
//! file, the absolute one is kept with the loaded project ([`Project::missing_media`]) and written
//! back, so saving a project whose media is away doesn't lose where the media was.

use std::fmt;
use std::path::{Component, Path, PathBuf};

use std::collections::BTreeMap;

use filmcraft_project::{MediaRef, Project, SavedMediaPaths};

pub use craft_docpath::Refused;

/// Why a stored path is not followed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotFollowed {
    /// The path is not a local file, or is not on the document's own share.
    Refused(Refused),
    /// The path is relative and the document has no file to take it from.
    NoDocumentFolder,
}

impl fmt::Display for NotFollowed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused(r) => r.fmt(f),
            Self::NoDocumentFolder => f.write_str("the path is relative and the project has not been saved"),
        }
    }
}

impl std::error::Error for NotFollowed {}

/// Settings ▸ Media ▸ Find media: which of a media file's two saved paths a project tries first
/// when it opens, the one relative to the project file or the absolute one (#5568). The other is
/// the fallback. It matters only when both name a file, e.g. a template folder copied whole while
/// the original is still in place: relative first uses the copy's media.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FindMedia {
    #[default]
    RelativeFirst,
    SavedLocationFirst,
}

impl FindMedia {
    /// The preference value (`media.findMedia`); anything unknown is the default.
    pub fn from_pref(value: &str) -> Self {
        if value == "savedLocationFirst" { Self::SavedLocationFirst } else { Self::RelativeFirst }
    }

    /// The session's choice.
    pub(crate) fn of(s: &crate::Session) -> Self {
        Self::from_pref(&s.prefs.media.find_media)
    }
}

/// The file to open for `stored`, a path or `file:` URL stored in the document at `document`
/// (None: a document without a file). A relative `document` is taken from the working directory,
/// where it was opened from.
pub fn resolve(stored: &str, document: Option<&Path>) -> Result<String, NotFollowed> {
    let document = document.filter(|d| !d.as_os_str().is_empty()).map(|d| std::path::absolute(d).unwrap_or_else(|_| d.to_path_buf()));
    let path: PathBuf = match craft_docpath::resolve_absolute(stored, document.as_deref()) {
        Ok(path) => path,
        // Without a document, a relative path resolves but stays relative.
        Err(Refused::Invalid) if document.is_none() && craft_docpath::resolve(stored, None).is_ok_and(|p| !foreign_root(&p)) => {
            return Err(NotFollowed::NoDocumentFolder);
        }
        Err(r) => return Err(NotFollowed::Refused(r)),
    };
    path.into_os_string().into_string().map_err(|_| NotFollowed::Refused(Refused::Invalid))
}

/// `file`, a path the media pool opens, in the spelling a record of a read keeps
/// ([`filmcraft_project::FileRecord::file`]): the path to the file it reaches now, symbolic links
/// resolved (`std::fs::canonicalize`), so `link/..` names the file the open reaches, not the one a
/// fold of its text gives. A path that reaches no file now, and one on a host without that
/// spelling (the web host's virtual paths), is kept as given.
pub(crate) fn spelled_out(file: &str) -> String {
    if cfg!(target_arch = "wasm32") {
        return file.to_string();
    }
    std::fs::canonicalize(file).ok().and_then(|p| p.into_os_string().into_string().ok()).map(ordinary_spelling).unwrap_or_else(|| file.to_string())
}

/// A path `canonicalize` gives in Windows' verbatim form (`\\?\C:\…`, `\\?\UNC\host\share\…`) in
/// its ordinary spelling (`C:\…`, `\\host\share\…`), the one stored paths, the media pool and the
/// file services use; std adds the long-path prefix itself where an open needs it. A path whose
/// ordinary spelling reads as something else (a reserved device name, a name of dots) keeps the
/// verbatim form.
fn ordinary_spelling(path: String) -> String {
    let ordinary = if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = path.strip_prefix(r"\\?\").filter(|rest| matches!(rest.as_bytes(), [letter, b':', b'\\', ..] if letter.is_ascii_alphabetic())) {
        rest.to_string()
    } else {
        return path;
    };
    match craft_docpath::classify(&ordinary) {
        craft_docpath::PathKind::Local | craft_docpath::PathKind::Network => ordinary,
        _ => path,
    }
}

/// Whether an unresolved `craft_docpath::resolve` result starts with a drive (`C:`) or a share
/// root (`\\`) outside Windows. Such a path names no file here, and no document folder makes it one.
fn foreign_root(path: &Path) -> bool {
    if cfg!(windows) {
        return false;
    }
    let b = path.as_os_str().as_encoded_bytes();
    b.starts_with(br"\\") || matches!((b.first(), b.get(1)), (Some(l), Some(b':')) if l.is_ascii_alphabetic())
}

/// `p` with every media and proxy `File` path in its stored form for a document written to
/// `document` (see `store_with_absolute`): paths beside the document are stored relative to its folder, so a
/// project and its media move together between drives, shares and machines. `document` = None (a
/// document without a file: the recovery journal of an unsaved project) keeps the paths as they
/// are, with the last known places of missing files beside them.
pub(crate) fn project_for_document<'p>(
    p: &'p Project,
    document: Option<&str>,
    follow: impl Fn(&str) -> Result<String, NotFollowed>,
) -> std::borrow::Cow<'p, Project> {
    // The web host opens only the files the user gave it, under their own virtual paths: a stored
    // path is the key, so it is stored as given.
    if cfg!(target_arch = "wasm32") {
        return std::borrow::Cow::Borrowed(p);
    }
    let document = document.filter(|d| !d.is_empty()).map(|d| std::path::absolute(d).unwrap_or_else(|_| PathBuf::from(d)));
    if document.is_none() && p.missing_media.is_empty() {
        return std::borrow::Cow::Borrowed(p);
    }
    let store = |path: &mut String| match &document {
        Some(document) => {
            let absolute;
            (*path, absolute) = store_media_path(p, path, document, &follow);
            absolute
        }
        None => last_known_place(p, path, &follow),
    };
    let mut out = p.clone();
    let mut saved = BTreeMap::new();
    for (id, it) in &mut out.items {
        let Some(m) = it.as_media_mut() else { continue };
        let mut entry = SavedMediaPaths::default();
        if let MediaRef::File { path } = &mut m.media {
            entry.media = store(path);
        }
        if let Some(MediaRef::File { path }) = &mut m.proxy {
            entry.proxy = store(path);
        }
        if entry != SavedMediaPaths::default() {
            saved.insert(*id, entry);
        }
    }
    out.saved_media_paths = saved;
    std::borrow::Cow::Owned(out)
}

/// Give each stored `File` path of `p` its file, resolved against `document` ([`resolve`]): a
/// loaded project holds openable paths, the stored form is only what a document writes. Where the
/// document also saved an absolute path ([`Project::saved_media_paths`]), the two are tried in the
/// `find` order and the first that names an existing file wins; with neither there, the relative
/// one is kept, and the absolute one is remembered for the next save ([`Project::missing_media`]).
/// A path that cannot be followed stays as stored — the media pool records it with the document
/// and refuses it, so the item reads as missing rather than opening something else.
pub(crate) fn absolutize(p: &mut Project, document: Option<&str>, find: FindMedia) {
    // Only a regular file counts, as in the missing-media check (`Services::file_size`): a folder
    // at one path must not stop the other from being tried.
    absolutize_with(p, document, find, |file| Path::new(file).is_file());
}

/// [`absolutize`], asking `exists` whether a path names a file. It is asked only for paths
/// [`resolve`] allows: looking at a refused one could already contact another computer.
pub(crate) fn absolutize_with(p: &mut Project, document: Option<&str>, find: FindMedia, exists: impl Fn(&str) -> bool) {
    // The saved paths are used up here on every host: a project that kept them in memory would
    // write them back beside paths relinked since, and a later open could pick the old file.
    let saved = std::mem::take(&mut p.saved_media_paths);
    // Web stored paths are the keys of the files the user gave the host: they stay as stored.
    if cfg!(target_arch = "wasm32") {
        return;
    }
    let document = document.filter(|d| !d.is_empty()).map(PathBuf::from);
    let mut missing = Vec::new();
    for (id, it) in &mut p.items {
        let Some(m) = it.as_media_mut() else { continue };
        let entry = saved.get(id);
        let mut open = |path: &mut String, saved: Option<&str>| {
            // Kept as the document has it: a path of another system may read as a file here. An
            // older document has only the one path, which such a reading would replace.
            let last_known = saved.map(str::to_string).or_else(|| path.starts_with('/').then(|| path.clone()));
            // the last answer: `open_path` stops at the first file there is
            let found = std::cell::Cell::new(None);
            let opened = open_path(path, saved, document.as_deref(), find, |file| {
                let there = exists(file);
                found.set(Some(there));
                there
            });
            let followed = opened.is_some();
            if let Some(file) = opened {
                *path = file;
            }
            if !found.get().unwrap_or_else(|| followed && exists(path)) {
                missing.push((path.clone(), last_known.filter(|l| l != path)));
            }
        };
        if let MediaRef::File { path } = &mut m.media {
            open(path, entry.and_then(|e| e.media.as_deref()));
        }
        if let Some(MediaRef::File { path }) = &mut m.proxy {
            open(path, entry.and_then(|e| e.proxy.as_deref()));
        }
    }
    for (path, last_known) in missing {
        p.note_missing_media(path, last_known);
    }
}

/// The file to open for media `stored` in the document at `document`, with `saved`, the absolute
/// path the document kept for it, as the other choice (`absolutize`). Both go through
/// [`resolve`], so the fallback follows the same rules as any stored path. None: `stored` cannot
/// be followed and nothing else names a file.
fn open_path(stored: &str, saved: Option<&str>, document: Option<&Path>, find: FindMedia, exists: impl Fn(&str) -> bool) -> Option<String> {
    let relative = resolve(stored, document).ok();
    let Some(saved) = saved.and_then(|a| resolve(a, document).ok()) else {
        return relative;
    };
    let order = match find {
        FindMedia::RelativeFirst => [relative.clone(), Some(saved)],
        FindMedia::SavedLocationFirst => [Some(saved), relative.clone()],
    };
    order.into_iter().flatten().find(|f| exists(f)).or(relative)
}

/// `p` with every media and proxy `File` path resolved by `follow`: the file a stored path points
/// to. Interchange documents name files for other apps to open, so they take the resolved path
/// rather than the stored one; a path `follow` cannot resolve is kept.
pub(crate) fn resolved_project(p: &Project, follow: impl Fn(&str) -> Result<String, NotFollowed>) -> Project {
    rewrite_paths(p, |path| follow(path).unwrap_or_else(|_| path.to_string()))
}

fn rewrite_paths(p: &Project, f: impl Fn(&str) -> String) -> Project {
    let mut out = p.clone();
    for it in out.items.values_mut() {
        if let Some(m) = it.as_media_mut() {
            if let MediaRef::File { path } = &mut m.media {
                *path = f(path);
            }
            if let Some(MediaRef::File { path }) = &mut m.proxy {
                *path = f(path);
            }
        }
    }
    out
}

/// The stored form alone (`store_with_absolute`).
#[cfg(test)]
fn store(path: &str, document: &Path, follow: impl Fn(&str) -> Result<String, NotFollowed>) -> String {
    store_with_absolute(path, document, follow).0
}

/// [`store_with_absolute`] for a media or proxy `path` of `p`. A file that was missing when `p` was
/// loaded, and still is, keeps the place it was last known at ([`Project::missing_media`]) as its
/// absolute path: `path` is only where the document looked for it.
pub(crate) fn store_media_path(p: &Project, path: &str, document: &Path, follow: impl Fn(&str) -> Result<String, NotFollowed>) -> (String, Option<String>) {
    let (stored, absolute) = store_with_absolute(path, document, &follow);
    (stored, last_known_place(p, path, follow).or(absolute))
}

/// The file at `path`, as a command names it, was found: no older place counts for it any more
/// ([`Project::missing_media`]). The entry has the path as [`resolve`] spells it.
pub(crate) fn note_found(p: &mut Project, path: &str) {
    if p.missing_media.is_empty() || p.missing_media.remove(path).is_some() {
        return;
    }
    let Some(whole) = std::path::absolute(path).ok().and_then(|f| f.into_os_string().into_string().ok()) else { return };
    // A path on a share is found only as it is spelled: the clip with the plain spelling may be one
    // the project may not open, and that stays missing.
    let Ok(spelled) = resolve(&whole, None) else { return };
    p.missing_media.remove(&spelled);
}

/// Where the file at `path` of `p` was last known to be ([`Project::missing_media`]), while it is
/// still missing. A path `follow` refuses is not looked at.
fn last_known_place(p: &Project, path: &str, follow: impl Fn(&str) -> Result<String, NotFollowed>) -> Option<String> {
    let last_known = p.missing_media.get(path)?.as_ref()?;
    (!follow(path).is_ok_and(|file| Path::new(&file).is_file())).then(|| last_known.clone())
}

/// The string to store for `path` in a document at `document` (made absolute by the caller):
/// `follow` resolves the path against the document it was stored in ([`crate::MediaPool::follow`],
/// which knows each stored path's document), then the resolved file is written relative to
/// `document`'s folder when [`resolve`] takes it back to the same file — the form that survives
/// the project and its media moving together. Anything else keeps an absolute path: a file on
/// another drive or share cannot be reached relatively, and a path `follow` cannot resolve is
/// stored as it was. With it comes the absolute path of the file when the stored form is
/// relative: the document keeps it as the fallback for a copy of the file that lands away from
/// its media (#5568).
pub(crate) fn store_with_absolute(path: &str, document: &Path, follow: impl Fn(&str) -> Result<String, NotFollowed>) -> (String, Option<String>) {
    let Ok(file) = follow(path) else { return (path.to_string(), None) };
    if !Path::new(&file).is_absolute() {
        return (path.to_string(), None);
    }
    // `follow` returns stored paths already normalised; a path the user gave is normalised here so
    // the round-trip check below compares like with like (`resolve` renders `.`/`..` away).
    let file = resolve(&file, None).unwrap_or(file);
    if let Some(rel) = relative(Path::new(&file), document)
        && resolve(&rel, Some(document)).as_deref() == Ok(file.as_str())
    {
        return (rel, Some(file));
    }
    (file, None)
}

/// `target` relative to `document`'s folder, `..` climbing out of it; `None` when they share no
/// root: a file cannot be reached relatively from another drive or share. The result uses `/`,
/// which [`resolve`] reads as a separator on every platform.
fn relative(target: &Path, document: &Path) -> Option<String> {
    let t: Vec<_> = target.components().collect();
    let d: Vec<_> = document.parent()?.components().collect();
    let common = t.iter().zip(d.iter()).take_while(|(a, b)| same_root_comp(a, b)).count();
    if common == 0 {
        return None;
    }
    let mut rel = String::new();
    for _ in common..d.len() {
        rel.push_str("../");
    }
    for (i, c) in t.iter().enumerate().skip(common) {
        if i > common {
            rel.push('/');
        }
        rel.push_str(&c.as_os_str().to_string_lossy());
    }
    (!rel.is_empty()).then_some(rel)
}

/// Component equality for the shared-prefix walk of [`relative`]: the two leading components are
/// the same root — on Windows also when drive letters differ only in case (`C:` and `c:` are the
/// same drive). Compared case-insensitively there only; a name that differs in case still points
/// to a different folder where the filesystem says so.
fn same_root_comp(a: &Component, b: &Component) -> bool {
    use std::path::Prefix;
    match (a, b) {
        (Component::Prefix(x), Component::Prefix(y)) => match (x.kind(), y.kind()) {
            (Prefix::Disk(l), Prefix::Disk(m)) | (Prefix::VerbatimDisk(l), Prefix::VerbatimDisk(m)) => l.eq_ignore_ascii_case(&m),
            _ => x == y,
        },
        _ => a == b,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A canonical Windows path comes back in the spelling the rest of FilmCraft uses, unless that
    /// spelling would name a device or another file.
    #[test]
    fn a_verbatim_path_is_read_in_its_ordinary_spelling() {
        for ordinary in [r"C:\Media\a.mov", r"d:\x"] {
            assert_eq!(ordinary_spelling(format!(r"\\?\{ordinary}")), ordinary);
        }
        assert_eq!(ordinary_spelling(r"\\?\UNC\host\share\a.mov".into()), r"\\host\share\a.mov");
        for kept in [r"\\?\C:\Media\CON.mov", r"\\?\C:\Media\...\a.mov", r"\\?\GLOBALROOT\Device\a", "/Users/a.mov"] {
            assert_eq!(ordinary_spelling(kept.into()), kept);
        }
    }

    #[test]
    fn relative_paths_are_taken_from_the_document_folder() {
        let dir = std::env::temp_dir().join("films");
        let doc = dir.join("cut.fcproj");
        assert_eq!(resolve("clip.mp4", Some(&doc)), Ok(dir.join("clip.mp4").to_string_lossy().into_owned()));
        assert_eq!(resolve("clip.mp4", None), Err(NotFollowed::NoDocumentFolder));
        assert_eq!(resolve(r"\\192.0.2.1\share\x.mp4", Some(&doc)), Err(NotFollowed::Refused(Refused::Network)));
        assert_eq!(resolve("file://192.0.2.1/s/x.mp4", Some(&doc)), Err(NotFollowed::Refused(Refused::Network)));
        assert_eq!(resolve("jar:take.mp4", Some(&doc)), Err(NotFollowed::Refused(Refused::Url)));
        // Colons in names: an alternate data stream or a URL on Windows, a plain character elsewhere.
        if cfg!(windows) {
            assert_eq!(resolve("media/take:2.mp4", Some(&doc)), Err(NotFollowed::Refused(Refused::Invalid)));
            assert_eq!(resolve("take:2.mp4", Some(&doc)), Err(NotFollowed::Refused(Refused::Url)));
        } else {
            assert_eq!(resolve("media/take:2.mp4", Some(&doc)), Ok(dir.join("media").join("take:2.mp4").to_string_lossy().into_owned()));
            assert_eq!(resolve("take:2.mp4", Some(&doc)), Ok(dir.join("take:2.mp4").to_string_lossy().into_owned()));
        }
    }

    /// Without a document a relative path waits for the document's folder; outside Windows a
    /// drive path names no file and is refused.
    #[test]
    fn foreign_drive_paths_without_a_document_are_refused() {
        for stored in ["clip.mp4", "../clip.mp4"] {
            assert_eq!(resolve(stored, None), Err(NotFollowed::NoDocumentFolder), "{stored}");
        }
        #[cfg(unix)]
        for stored in [r"C:\x", r"C:x", "file:///C:/x/clip.mp4"] {
            assert_eq!(resolve(stored, None), Err(NotFollowed::Refused(Refused::Invalid)), "{stored}");
        }
    }

    fn as_given(p: &str) -> Result<String, NotFollowed> {
        Ok(p.to_string())
    }

    #[test]
    fn store_writes_paths_relative_to_the_document() {
        let dir = std::env::temp_dir().join("films");
        let doc = dir.join("cut.fcproj");
        let dir = dir.to_string_lossy().replace('\\', "/");
        // beside, inside and above the document's folder: relative forms resolve back
        assert_eq!(store(&format!("{dir}/a.mp4"), &doc, as_given), "a.mp4");
        assert_eq!(store(&format!("{dir}/media/a.mp4"), &doc, as_given), "media/a.mp4");
        let media = Path::new(&dir).parent().map(|p| p.join("m.mp4").to_string_lossy().replace('\\', "/"));
        if let Some(m) = media {
            assert_eq!(store(&m, &doc, as_given), "../m.mp4");
        }
        // a stored relative path from an older document is rebased onto the new one
        let old = std::env::temp_dir().join("old").join("cut.fcproj");
        let follow = |p: &str| resolve(p, Some(&old));
        let rel = store("media/a.mp4", &doc, follow);
        assert_eq!(resolve(&rel, Some(&doc)), resolve("media/a.mp4", Some(&old)));
        // a relative path with no document behind it is stored as it was
        assert_eq!(store("media/a.mp4", &doc, |_| Err(NotFollowed::NoDocumentFolder)), "media/a.mp4");
        assert_eq!(store(r"\\192.0.2.1\share\x.mp4", &doc, |_| Err(NotFollowed::Refused(Refused::Network))), r"\\192.0.2.1\share\x.mp4");
    }

    #[test]
    fn store_keeps_a_path_that_cannot_go_relative() {
        // another drive has no relative form (Windows; on Unix every path shares the one root)
        if cfg!(windows) {
            assert_eq!(store(r"D:\m\a.mp4", Path::new(r"C:\p\c.fcproj"), as_given), r"D:\m\a.mp4");
        } else {
            assert_eq!(store("/m/a.mp4", Path::new("/p/c.fcproj"), as_given), "../m/a.mp4");
        }
        // a network path stays as given: it is only allowed on the document's own share
        let doc = Path::new(if cfg!(windows) { r"\\srv\share\p\c.fcproj" } else { "/p/c.fcproj" });
        assert_eq!(store(r"\\other\share\a.mp4", doc, as_given), r"\\other\share\a.mp4");
    }

    /// The relative path and the saved absolute one are tried in the Find media order; the first
    /// that names a file wins, and with neither there the relative one is kept.
    #[test]
    fn open_path_tries_both_saved_paths_in_the_chosen_order() {
        let dir = std::env::temp_dir().join("films");
        let doc = dir.join("copy").join("cut.fcproj");
        let beside = resolve("media/a.mp4", Some(&doc)).unwrap();
        let saved = dir.join("templates").join("media").join("a.mp4").to_string_lossy().into_owned();
        let both = |_: &str| true;
        let only_saved = |f: &str| f == saved;
        let neither = |_: &str| false;
        use FindMedia::*;
        assert_eq!(open_path("media/a.mp4", Some(&saved), Some(&doc), RelativeFirst, both), Some(beside.clone()));
        assert_eq!(open_path("media/a.mp4", Some(&saved), Some(&doc), SavedLocationFirst, both), Some(saved.clone()));
        assert_eq!(open_path("media/a.mp4", Some(&saved), Some(&doc), RelativeFirst, only_saved), Some(saved.clone()));
        assert_eq!(open_path("media/a.mp4", Some(&saved), Some(&doc), SavedLocationFirst, neither), Some(beside.clone()));
        // The saved path follows the same rules as any stored path: another computer's share is
        // not opened, however the order puts it.
        let share = r"\\192.0.2.1\share\a.mp4";
        assert_eq!(open_path("media/a.mp4", Some(share), Some(&doc), SavedLocationFirst, both), Some(beside));
    }

    /// Opening takes only a regular file: a folder at the relative path doesn't stop the saved
    /// path from being used.
    #[test]
    fn absolutize_skips_a_folder_where_the_media_file_was() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let copy = dir.join("copy");
        std::fs::create_dir_all(copy.join("media").join("a.mp4")).unwrap();
        let original = dir.join("templates").join("a.mp4");
        std::fs::create_dir_all(original.parent().unwrap()).unwrap();
        std::fs::write(&original, b"not really a movie").unwrap();
        let mut p = Project::new("t");
        let id = p.add_item(
            "a",
            filmcraft_project::Label::Blue,
            filmcraft_project::ItemKind::Media(Box::new(filmcraft_project::MediaClip {
                media: MediaRef::File { path: "media/a.mp4".into() },
                info: filmcraft_media::MediaInfo {
                    name: "a.mp4".into(),
                    kind: filmcraft_media::MediaKind::Movie,
                    duration: filmcraft_time::Tick(1),
                    video: None,
                    audio_streams: vec![],
                    container: String::new(),
                    start_timecode: None,
                    drop_frame_timecode: false,
                    file_size: None,
                },
                interpret: Default::default(),
                mark_in: None,
                mark_out: None,
                markers: vec![],
                offline: false,
                proxy: None,
                proxy_made_from: None,
                identity: None,
                last_read: None,
            })),
            None,
        );
        let original = original.to_string_lossy().into_owned();
        p.saved_media_paths.insert(id, SavedMediaPaths { media: Some(original.clone()), proxy: None });
        absolutize(&mut p, copy.join("cut.fcproj").to_str(), FindMedia::RelativeFirst);
        assert_eq!(p.item(id).and_then(|i| i.as_media()).map(|m| &m.media), Some(&MediaRef::File { path: original }));
        assert!(p.saved_media_paths.is_empty());
    }

    /// Save writes the absolute path beside each relative one, and only beside relative ones.
    #[test]
    fn store_keeps_the_absolute_path_of_a_relative_one() {
        let dir = std::env::temp_dir().join("films");
        let doc = dir.join("cut.fcproj");
        let file = dir.join("media").join("a.mp4").to_string_lossy().into_owned();
        let (stored, saved) = store_with_absolute(&file, &doc, as_given);
        assert!(!Path::new(&stored).is_absolute());
        assert_eq!(saved.as_deref().map(|s| resolve(s, None)), Some(resolve(&stored, Some(&doc))));
        assert_eq!(store_with_absolute("media/a.mp4", &doc, |_| Err(NotFollowed::NoDocumentFolder)).1, None);
    }

    #[test]
    fn project_for_document_rewrites_media_and_proxy_paths() {
        let dir = std::env::temp_dir().join("films");
        let doc = dir.join("cut.fcproj");
        let mut p = Project::new("t");
        let info = filmcraft_media::MediaInfo {
            name: "a.mp4".into(),
            kind: filmcraft_media::MediaKind::Movie,
            duration: filmcraft_time::Tick(1),
            video: None,
            audio_streams: vec![],
            container: String::new(),
            start_timecode: None,
            drop_frame_timecode: false,
            file_size: None,
        };
        let id = p.add_item(
            "a",
            filmcraft_project::Label::Blue,
            filmcraft_project::ItemKind::Media(Box::new(filmcraft_project::MediaClip {
                media: MediaRef::File { path: dir.join("a.mp4").to_string_lossy().into_owned() },
                info,
                interpret: Default::default(),
                mark_in: None,
                mark_out: None,
                markers: vec![],
                offline: false,
                proxy: Some(MediaRef::File { path: dir.join("a.proxy.mp4").to_string_lossy().into_owned() }),
                proxy_made_from: None,
                identity: None,
                last_read: None,
            })),
            None,
        );
        let stored = project_for_document(&p, Some(doc.to_str().unwrap_or_default()), as_given);
        let m = stored.item(id).and_then(|i| i.as_media());
        assert_eq!(m.map(|m| &m.media), Some(&MediaRef::File { path: "a.mp4".into() }));
        assert_eq!(m.and_then(|m| m.proxy.as_ref()), Some(&MediaRef::File { path: "a.proxy.mp4".into() }));
        // the session's project keeps the paths it had
        let m = p.item(id).and_then(|i| i.as_media());
        assert!(matches!(m.map(|m| &m.media), Some(MediaRef::File { path }) if path.starts_with(dir.to_string_lossy().as_ref())));
        assert!(matches!(project_for_document(&p, None, as_given), std::borrow::Cow::Borrowed(_)));
    }
}
