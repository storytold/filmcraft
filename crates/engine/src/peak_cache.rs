//! Waveform peaks kept in the media cache, so a file's waveform shows at once the next time a
//! project that uses it opens, instead of after its whole sound is decoded again.
//!
//! - **Key.** An entry is found by the file that supplies the sound ([`MediaIdentity`]: size and
//!   content fingerprint), its modification time, the audio stream and the length read. The
//!   fingerprint reads only the two ends of the file, so the time is what tells an edit in the
//!   middle. The whole key is stored in the entry and compared on read. The path is not part of
//!   it: a moved file keeps its waveform, and the cache names no folders of the user's.
//! - **What is stored.** Only peaks of a whole, successful read of the original file
//!   ([`Session::peak_request`]): never the offline slate's silence, a read that stopped early, or
//!   a proxy's sound.
//! - **Safety.** Entries are written to a temporary file and renamed into place. An entry that is
//!   too large, cut short, damaged (its checksum), or has another version or key is a miss and is
//!   written again.
//! - **Cleaning.** The folder is part of the media cache, so Media Cache ▸ Delete… and the
//!   automatic deletion policy remove its entries like any other cache file.

use std::path::{Path, PathBuf};

use filmcraft_media::SharedSource;
use filmcraft_project::{FileStamp, ItemId, MediaIdentity, MediaRef};
use serde::{Deserialize, Serialize};

use crate::transcript_cache::{read_entry, write_entry};
use crate::{Services, Session};

/// The media cache subfolder that holds waveform peaks.
pub const FOLDER: &str = "Waveforms";

/// What a cached peak list must match to be reused.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Key {
    /// The file's size and content fingerprint when its sound was read.
    pub identity: MediaIdentity,
    /// The file's size and modification time then.
    pub stamp: FileStamp,
    /// The audio stream of the file.
    pub stream: usize,
    /// The length read, in ticks.
    pub duration: i64,
}

/// Where the peaks of one item's audio stream may be cached, and for which file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    /// The media cache folder.
    pub cache: PathBuf,
    /// The file that supplies the sound.
    pub path: String,
    /// The stamp of the file whose sound is read; a file that has changed since is not cached until
    /// the project reads it again, as its open source still has the old sound.
    pub read_as: FileStamp,
    /// Its content identity: another file can have the same stamp.
    pub identity: MediaIdentity,
    pub stream: usize,
    pub duration: i64,
}

impl Request {
    /// The key of the file as it is now. It reads up to 2 MiB of the file, so it belongs on a
    /// worker thread.
    pub fn key(&self, services: &dyn Services) -> Option<Key> {
        let file = services.reader(&self.path)?.ok()?;
        let stamp = FileStamp::new(file.len(), file.modified()?);
        if self.read_as != stamp {
            return None;
        }
        let identity = crate::relink::identity_of_reader(&*file).ok()?;
        if identity != self.identity {
            return None;
        }
        Some(Key { identity, stamp, stream: self.stream, duration: self.duration })
    }
}

impl Session {
    /// Where the peaks of audio stream `stream` of `item` may be cached: `None` without a media
    /// cache folder, for a file without a modification time or a known identity, and for an item
    /// whose sound is not read from its own original file (a generator, a nested sequence, offline
    /// media, or one that plays a proxy). `source` is the item's source the sound is read from.
    pub fn peak_request(&self, item: ItemId, stream: usize, source: &SharedSource) -> Option<Request> {
        let cache = self.media_cache_dir()?;
        let (root, media, _) = self.project.resolve_media(item)?;
        let MediaRef::File { .. } = &media.media else { return None };
        if media.offline || (self.media.use_proxies() && media.proxy.is_some() && !media.proxy_is_stale()) {
            return None;
        }
        let path = self.media.audio_source_path(&self.project, item, &*self.services)?;
        // the pool's record of the file it opened; a source an import or a link put in the pool comes with the item's
        // record of its read
        let opened = self.media.opened_read(root, source)?;
        let read = opened.as_ref().filter(|read| read.stamp.is_some()).or(media.last_read.as_ref())?;
        let (read_as, identity) = (read.stamp?, read.identity?);
        Some(Request { cache, path, read_as, identity, stream, duration: media.duration().0 })
    }
}

/// Starts every entry, with the version of its format.
const MAGIC: [u8; 8] = *b"FCWAVE01";

/// Largest entry read back or written: the most peaks a waveform keeps (over 24 hours of sound).
const MAX_ENTRY_BYTES: u64 = (128 << 20) + (64 << 10);

/// The entry's file name: the file's fingerprint, then a hash of the whole key.
fn file_name(key: &[u8], identity: &MediaIdentity) -> String {
    let hash = crate::relink::fingerprint(key.len() as u64, key, &[]);
    format!("{:016x}-{hash:016x}.peaks", identity.fingerprint)
}

/// The cached peaks for `key`, if there is a sound entry.
pub fn load(cache: &Path, key: &Key) -> Option<Vec<(f32, f32)>> {
    let key_bytes = serde_json::to_vec(key).ok()?;
    let entry = read_entry(&cache.join(FOLDER), &file_name(&key_bytes, &key.identity), MAX_ENTRY_BYTES)?;
    // magic, the key's length and the key, the peaks' checksum, the peaks
    let rest = entry.strip_prefix(&MAGIC)?;
    let (key_len, rest) = rest.split_first_chunk::<4>()?;
    let (stored_key, rest) = rest.split_at_checked(u32::from_le_bytes(*key_len) as usize)?;
    let (sum, peaks) = rest.split_first_chunk::<8>()?;
    if stored_key != key_bytes || u64::from_le_bytes(*sum) != checksum(peaks) {
        return None;
    }
    let (pairs, []) = peaks.as_chunks::<8>() else { return None };
    let float = |b: &[u8]| b.first_chunk::<4>().map(|b| f32::from_le_bytes(*b)).filter(|v| v.is_finite());
    pairs.iter().map(|pair| Some((float(&pair[..4])?, float(&pair[4..])?))).collect()
}

/// Store `peaks` for `key`, replacing any entry of the same name. Nothing is left behind on failure.
pub fn store(cache: &Path, key: &Key, peaks: &[(f32, f32)]) -> std::io::Result<()> {
    let key_bytes = serde_json::to_vec(key).map_err(std::io::Error::other)?;
    let data: Vec<u8> = peaks.iter().flat_map(|(lo, hi)| [lo.to_le_bytes(), hi.to_le_bytes()]).flatten().collect();
    let key_len = u32::try_from(key_bytes.len()).map_err(std::io::Error::other)?;
    let entry = [&MAGIC[..], &key_len.to_le_bytes(), &key_bytes, &checksum(&data).to_le_bytes(), &data].concat();
    if entry.len() as u64 > MAX_ENTRY_BYTES {
        return Err(std::io::Error::other(format!("the waveform is {} bytes, over the {MAX_ENTRY_BYTES}-byte limit", entry.len())));
    }
    write_entry(&cache.join(FOLDER), &file_name(&key_bytes, &key.identity), &entry)
}

fn checksum(peaks: &[u8]) -> u64 {
    crate::relink::fingerprint(peaks.len() as u64, peaks, &[])
}

#[cfg(test)]
mod tests {
    use super::*;

    const PEAKS: [(f32, f32); 3] = [(-0.5, 0.25), (0.0, 0.0), (-1.5, 1.5)];

    fn request(dir: &Path, bytes: &[u8]) -> Request {
        let path = dir.join("voice.wav");
        std::fs::write(&path, bytes).unwrap();
        let path = path.to_string_lossy().into_owned();
        Request { cache: dir.join("Media Cache"), read_as: stamp(&path), identity: identity(&path), path, stream: 0, duration: 48 }
    }

    fn stamp(path: &str) -> FileStamp {
        crate::FsServices.file_stamp(path).unwrap().expect("the file system keeps times")
    }

    fn identity(path: &str) -> MediaIdentity {
        crate::relink::identity_of_reader(&*crate::FsServices.reader(path).unwrap().unwrap()).unwrap()
    }

    /// The key of the file as it is now, for a source opened now.
    fn key(r: &Request) -> Key {
        Request { read_as: stamp(&r.path), identity: identity(&r.path), ..r.clone() }.key(&crate::FsServices).expect("a readable file has a key")
    }

    fn entry(cache: &Path) -> PathBuf {
        let files: Vec<_> = std::fs::read_dir(cache.join(FOLDER)).unwrap().map(|f| f.unwrap().path()).collect();
        assert_eq!(files.len(), 1, "one entry and no temporary file: {files:?}");
        files.into_iter().next().unwrap()
    }

    #[test]
    fn stored_peaks_come_back_for_the_same_file_only() {
        let dir = tempfile::tempdir().unwrap();
        let r = request(dir.path(), b"the first recording");
        let first = key(&r);
        assert_eq!(load(&r.cache, &first), None, "nothing is cached yet");
        store(&r.cache, &first, &PEAKS).unwrap();
        assert_eq!(load(&r.cache, &first).as_deref(), Some(&PEAKS[..]));
        // another stream, another length
        assert_eq!(load(&r.cache, &Key { stream: 1, ..first.clone() }), None);
        assert_eq!(load(&r.cache, &Key { duration: 96, ..first.clone() }), None);
        // the same file moved
        let moved = dir.path().join("moved.wav");
        std::fs::rename(&r.path, &moved).unwrap();
        let moved = Request { path: moved.to_string_lossy().into_owned(), ..r.clone() };
        assert_eq!(load(&r.cache, &key(&moved)).as_deref(), Some(&PEAKS[..]), "a moved file keeps its waveform");
        // another recording of the same length in its place
        let other = request(dir.path(), b"the other recording");
        assert_eq!(load(&r.cache, &key(&other)), None);
    }

    /// An edit in the middle of a long file leaves its size and both its ends as they were.
    #[test]
    fn a_file_edited_in_the_middle_is_read_again() {
        let dir = tempfile::tempdir().unwrap();
        let mut bytes = vec![7u8; 5 << 20];
        let r = request(dir.path(), &bytes);
        let before = key(&r);
        bytes[2 << 20] = 9;
        std::fs::write(&r.path, &bytes).unwrap();
        let file = std::fs::File::options().write(true).open(&r.path).unwrap();
        file.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(5)).unwrap();
        let after = key(&r);
        assert_eq!(after.identity, before.identity, "the premise: the two ends did not change");
        assert_ne!(after, before);
    }

    #[test]
    fn a_file_changed_since_the_project_read_it_has_no_key() {
        let dir = tempfile::tempdir().unwrap();
        let r = request(dir.path(), b"a recording");
        let now = key(&r).stamp;
        assert!(Request { read_as: now, ..r.clone() }.key(&crate::FsServices).is_some());
        let old = FileStamp { modified: now.modified - 1, ..now };
        assert_eq!(Request { read_as: old, ..r }.key(&crate::FsServices), None);
    }

    #[test]
    fn a_damaged_entry_is_a_miss_and_is_written_again() {
        let dir = tempfile::tempdir().unwrap();
        let r = request(dir.path(), b"a recording");
        let k = key(&r);
        store(&r.cache, &k, &PEAKS).unwrap();
        let path = entry(&r.cache);
        let good = std::fs::read(&path).unwrap();
        let mut flipped = good.clone();
        *flipped.last_mut().unwrap() ^= 0x40;
        let mut longer = good.clone();
        longer.push(0);
        for bad in [&good[..good.len() - 1], &good[..6], &[], &flipped, &longer] {
            std::fs::write(&path, bad).unwrap();
            assert_eq!(load(&r.cache, &k), None, "{} of {} bytes", bad.len(), good.len());
        }
        store(&r.cache, &k, &PEAKS).unwrap();
        assert_eq!(load(&r.cache, &k).as_deref(), Some(&PEAKS[..]));
        assert_eq!(entry(&r.cache), path);
    }

    /// Only an original file's own sound is cached: not generated media, offline media or a proxy's.
    #[test]
    fn only_an_original_file_has_a_place_in_the_cache() {
        use serde_json::json;
        let dir = tempfile::tempdir().unwrap();
        let mut s = Session::default();
        let path = dir.path().join("tone.wav");
        std::fs::write(&path, crate::voiceover::write_wav_f32(&[0.25; 4_800], 48_000)).unwrap();
        let item = ItemId(s.execute("file.import", json!({"paths": [path.to_string_lossy()]})).unwrap()["items"][0].as_u64().unwrap());
        let source = s.source(item).unwrap();
        assert_eq!(s.peak_request(item, 0, &source), None, "a session without a data folder has no cache");
        s.prefs_path = Some(dir.path().join("data").join("preferences.json"));
        let request = s.peak_request(item, 0, &source).expect("an imported sound file");
        assert!(request.key(&*s.services).is_some(), "the file is as the project read it: {request:?}");
        assert!(request.cache.starts_with(dir.path()));
        std::sync::Arc::make_mut(&mut s.project).item_mut(item).unwrap().as_media_mut().unwrap().offline = true;
        assert_eq!(s.peak_request(item, 0, &source), None, "offline media plays silence");
    }

    /// An item of an older project has no record of its file's read, but its open source knows the file it reads: one put
    /// in its place never gets the old sound's peaks, whether before or after they are asked for, and also when it has
    /// the same size and modification time (`cp -p`, a restored backup). Opened again, it gets peaks of its own.
    #[test]
    fn a_file_replaced_under_an_open_source_has_no_key() {
        use serde_json::json;
        for same_stamp in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let mut s = Session { prefs_path: Some(dir.path().join("data").join("preferences.json")), ..Session::default() };
            let path = dir.path().join("tone.wav");
            let spelled = path.to_string_lossy().into_owned();
            std::fs::write(&path, crate::voiceover::write_wav_f32(&[0.25; 4_800], 48_000)).unwrap();
            let item = ItemId(s.execute("file.import", json!({"paths": [spelled]})).unwrap()["items"][0].as_u64().unwrap());
            std::sync::Arc::make_mut(&mut s.project).item_mut(item).unwrap().as_media_mut().unwrap().last_read = None;
            s.media.remove(item);
            let source = s.source(item).unwrap();
            let request = s.peak_request(item, 0, &source).expect("it can be cached all the same");
            let old = request.key(&*s.services).expect("the file the source reads");
            store(&request.cache, &old, &PEAKS).unwrap();

            let other = dir.path().join("other.wav");
            let samples = if same_stamp { 4_800 } else { 9_600 };
            std::fs::write(&other, crate::voiceover::write_wav_f32(&vec![0.5; samples], 48_000)).unwrap();
            if same_stamp {
                let time = std::fs::metadata(&path).unwrap().modified().unwrap();
                std::fs::File::options().write(true).open(&other).unwrap().set_modified(time).unwrap();
            }
            let before = stamp(&spelled);
            std::fs::rename(&other, &path).unwrap();
            assert_eq!(stamp(&spelled) == before, same_stamp, "the premise: whether the stamp tells the two files apart");
            assert_eq!(request.key(&*s.services), None, "replaced before the sound is read");
            assert_eq!(s.peak_request(item, 0, &source).and_then(|r| r.key(&*s.services)), None, "replaced before the peaks are asked for");

            // the pool opens the new file, as a frame worker can, while the old source is still being read
            s.media.remove(item);
            let reopened = s.source(item).unwrap();
            let new = s.peak_request(item, 0, &reopened).and_then(|r| r.key(&*s.services)).expect("the new file has a key");
            assert_eq!(load(&request.cache, &new), None, "the new file's sound is read, not the old peaks");
            assert_eq!(s.peak_request(item, 0, &source), None, "the old source's sound is not the new file's");
        }
    }

    /// Another recording of the same size, with the modification time of the one it replaces (`cp -p`, a restored
    /// backup), never gets the old sound's peaks: the item's record knows the content it read.
    #[test]
    fn a_replacement_of_the_same_size_and_time_has_no_key() {
        use serde_json::json;
        let dir = tempfile::tempdir().unwrap();
        let mut s = Session { prefs_path: Some(dir.path().join("data").join("preferences.json")), ..Session::default() };
        let path = dir.path().join("tone.wav");
        let spelled = path.to_string_lossy().into_owned();
        std::fs::write(&path, crate::voiceover::write_wav_f32(&[0.25; 4_800], 48_000)).unwrap();
        let item = ItemId(s.execute("file.import", json!({"paths": [spelled]})).unwrap()["items"][0].as_u64().unwrap());
        let source = s.source(item).unwrap();
        let before = stamp(&spelled);
        assert!(s.peak_request(item, 0, &source).is_some_and(|r| r.key(&*s.services).is_some()), "the file it read");

        let other = dir.path().join("other.wav");
        std::fs::write(&other, crate::voiceover::write_wav_f32(&[0.5; 4_800], 48_000)).unwrap();
        let time = std::fs::metadata(&path).unwrap().modified().unwrap();
        std::fs::File::options().write(true).open(&other).unwrap().set_modified(time).unwrap();
        std::fs::rename(&other, &path).unwrap();
        assert_eq!(stamp(&spelled), before, "the premise: the stamp does not tell the two files apart");
        assert_eq!(s.peak_request(item, 0, &source).and_then(|r| r.key(&*s.services)), None);
    }

    /// Media Cache ▸ Delete… removes the waveforms with everything else.
    #[test]
    fn cleaning_the_media_cache_removes_the_waveforms() {
        let dir = tempfile::tempdir().unwrap();
        let r = request(dir.path(), b"a recording");
        store(&r.cache, &key(&r), &PEAKS).unwrap();
        assert_eq!(crate::settings::clean(&r.cache, None).0, 1);
        assert_eq!(load(&r.cache, &key(&r)), None);
    }
}
