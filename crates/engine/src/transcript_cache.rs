//! Transcripts kept in the media cache for re-use (Settings ▸ Media Analysis & Transcription ▸
//! Cache analysis results for re-use: **In the Media Cache**).
//!
//! `transcript.generate` stores what the recogniser returned for a file in
//! `<media cache>/Transcripts/`, and looks there before running it again, so the same file
//! imported into another project on this computer is not transcribed twice. With **In the
//! project** nothing is read or written here: transcripts live only in the `.fcproj`.
//!
//! - **Key.** An entry is found by the file's identity ([`MediaIdentity`]: size and content
//!   fingerprint, read from the file when transcribing), the item's duration, the model id and the
//!   recognition options (requested language or auto-detect, speaker labelling and its speaker
//!   limit). The whole key is stored in the entry and compared on read, so a different model,
//!   language or option never reuses an entry, even if two keys share a file name.
//! - **What is stored.** Only a transcript of the file's own audio: not one made from a proxy, from
//!   the offline slate's silence, or from a read the host deferred while still fetching the file.
//! - **Safety.** Entries are written to a temporary file and renamed into place. An entry over
//!   [`MAX_ENTRY_BYTES`] is not written (the project keeps its transcript), and a read stops
//!   there; an entry that is too large, cannot be parsed, has another version or key, lacks a
//!   transcript field, or is not a normalized, well-formed transcript ([`Transcript::normalize`],
//!   [`Transcript::check`]) is a miss and is written again after transcribing.
//! - **Cleaning.** The folder is part of the media cache, so Media Cache ▸ Delete… and the
//!   automatic deletion policy remove its entries like any other cache file.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use filmcraft_project::{MediaIdentity, Speaker, Transcript, Word};
use serde::{Deserialize, Serialize};

/// The media cache subfolder that holds transcripts.
pub const FOLDER: &str = "Transcripts";

/// Largest entry read back (a ten-hour recording's transcript is a few MiB).
pub const MAX_ENTRY_BYTES: u64 = 64 << 20;

/// Format of an entry; an entry with another version is a miss.
const VERSION: u32 = 1;

/// What a cached transcript must match to be reused.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Key {
    /// The file's size and content fingerprint when it was transcribed.
    pub identity: MediaIdentity,
    /// MXF channel counts in stream order, before or after legacy restoration.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mxf_channels: Vec<u32>,
    /// The media item's duration in ticks: the length of audio that was transcribed.
    pub duration: i64,
    /// The recogniser's model id ([`craft_asr::transcribe::Transcriber::id`]).
    pub model: String,
    /// The language asked for; `None` = auto-detect.
    pub language: Option<String>,
    /// Speakers were labelled.
    pub diarize: bool,
    /// The speaker limit (0 when speakers were not labelled, since it changes nothing then).
    pub max_speakers: usize,
}

#[derive(Serialize)]
struct Entry<'a> {
    version: u32,
    key: &'a Key,
    transcript: &'a Transcript,
}

/// An entry as read back. Unlike [`Transcript`], whose fields all have defaults, every field
/// [`store`] writes is required, so an entry that lost one is a miss, not an empty transcript.
#[derive(Deserialize)]
struct StoredEntry {
    version: u32,
    key: Key,
    transcript: StoredTranscript,
}

#[derive(Deserialize)]
struct StoredTranscript {
    language: String,
    source: String,
    speakers: Vec<Speaker>,
    words: Vec<Word>,
}

/// `<media cache>/Transcripts`.
pub fn dir(cache: &Path) -> PathBuf {
    cache.join(FOLDER)
}

/// The entry's file name: the file's fingerprint, then a hash of the whole key.
fn file_name(key: &Key) -> Option<String> {
    let bytes = serde_json::to_vec(key).ok()?;
    let hash = crate::relink::fingerprint(bytes.len() as u64, &bytes, &[]);
    Some(format!("{:016x}-{hash:016x}.json", key.identity.fingerprint))
}

/// Whether [`store`] makes files of this name: an entry, or the temporary file it is written to
/// (`.<entry>.<process>-<count>.tmp`).
pub(crate) fn is_entry_name(name: &str) -> bool {
    use crate::previews::number;
    let is_hash = |s: &str| s.len() == 16 && s.bytes().all(|b| b.is_ascii_hexdigit());
    let is_job = |s: &str| s.split_once('-').is_some_and(|(process, count)| number::<u32>(process).is_some() && number::<u64>(count).is_some());
    let is_entry = |s: &str| s.strip_suffix(".json").and_then(|s| s.split_once('-')).is_some_and(|(file, key)| is_hash(file) && is_hash(key));
    match name.strip_prefix('.').and_then(|s| s.strip_suffix(".tmp")) {
        Some(tmp) => tmp.rsplit_once('.').is_some_and(|(entry, job)| is_entry(entry) && is_job(job)),
        None => is_entry(name),
    }
}

/// Whether the file at `path` starts as [`store`] writes an entry of any version, which no project does.
pub(crate) fn holds_entry(path: &Path) -> bool {
    let mut head = Vec::new();
    let read = std::fs::File::open(path).and_then(|f| f.take(32).read_to_end(&mut head));
    let version = head.strip_prefix(b"{\"version\":").unwrap_or_default();
    let digits = version.iter().take_while(|b| b.is_ascii_digit()).count();
    read.is_ok() && digits > 0 && version[digits..].starts_with(b",\"key\":")
}

/// `dir` exists and is a real folder, not a link to one somewhere else.
fn real_dir(dir: &Path) -> bool {
    std::fs::symlink_metadata(dir).is_ok_and(|m| m.file_type().is_dir())
}

/// The cached transcript for `key`, if there is a sound one.
pub fn load(cache: &Path, key: &Key) -> Option<Transcript> {
    let dir = dir(cache);
    if !real_dir(&dir) {
        return None;
    }
    let path = dir.join(file_name(key)?);
    // Only a plain file: opening a named pipe would wait for a writer, and a link leads elsewhere.
    if !std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_file()) {
        return None;
    }
    let file = std::fs::File::open(&path).ok()?;
    if !file.metadata().is_ok_and(|m| m.is_file() && m.len() <= MAX_ENTRY_BYTES) {
        return None;
    }
    let mut bytes = Vec::new();
    // The length can change after the check; never read past the cap.
    file.take(MAX_ENTRY_BYTES + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > MAX_ENTRY_BYTES {
        return None;
    }
    let entry: StoredEntry = serde_json::from_slice(&bytes).ok()?;
    if entry.version != VERSION || entry.key != *key {
        return None;
    }
    let StoredTranscript { language, source, speakers, words } = entry.transcript;
    let t = Transcript { language, source, speakers, words };
    // Entries are stored normalized; one that normalizing would change was altered or damaged.
    let mut normal = t.clone();
    normal.normalize();
    (normal == t && t.check().is_ok()).then_some(t)
}

/// Store `t` for `key`, replacing any entry of the same name. Nothing is left behind on failure.
/// An entry larger than [`MAX_ENTRY_BYTES`], which [`load`] would never read back, is refused
/// before anything is written, so an existing entry of that name stays as it was.
pub fn store(cache: &Path, key: &Key, t: &Transcript) -> std::io::Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let name = file_name(key).ok_or_else(|| std::io::Error::other("the cache key cannot be encoded"))?;
    let entry = Entry { version: VERSION, key, transcript: t };
    let bytes = serde_json::to_vec(&entry).map_err(std::io::Error::other)?;
    if bytes.len() as u64 > MAX_ENTRY_BYTES {
        return Err(std::io::Error::other(format!("the entry is {} bytes, over the {MAX_ENTRY_BYTES}-byte limit", bytes.len())));
    }
    let dir = dir(cache);
    std::fs::create_dir_all(&dir)?;
    if !real_dir(&dir) {
        return Err(std::io::Error::other(format!("{} is not a folder", dir.display())));
    }
    let tmp = dir.join(format!(".{name}.{}-{}.tmp", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    let written = std::fs::File::create_new(&tmp).and_then(|mut f| f.write_all(&bytes)).and_then(|()| std::fs::rename(&tmp, dir.join(&name)));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}
