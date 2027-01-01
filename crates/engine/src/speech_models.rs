//! FilmCraft's speech-model folder: what is on disk for a craft-asr catalogue model, removing it,
//! the licences the download notice discloses, and the download job's fetch with byte progress and
//! Cancel.
//!
//! The catalogue, the consent gate and the verified download are craft-asr's
//! ([`craft_asr::transcribe::models`], [`craft_asr::download_with`]). The model folder is
//! FilmCraft's: `<data dir>/models/<id>/`, as [`crate::transcript::models_dir`] names it.

use std::path::Path;

use craft_asr::transcribe::models::{ModelInfo, model_dir};
use serde::Serialize;

/// One licence the download notice and `transcript.models` disclose for a model.
#[derive(Clone, Copy, Debug, Serialize)]
pub struct LicenceLabel {
    /// What it covers: `"weights"` or `"files"`.
    pub covers: &'static str,
    /// The licence as the publisher names it.
    pub name: &'static str,
    /// Who states it.
    pub stated_by: &'static str,
    /// The terms.
    pub url: &'static str,
}

static WHISPER_LICENCES: &[LicenceLabel] = &[
    LicenceLabel { covers: "weights", name: "MIT", stated_by: "OpenAI", url: "https://github.com/openai/whisper/blob/main/LICENSE" },
    LicenceLabel { covers: "files", name: "Apache-2.0", stated_by: "Hugging Face", url: "https://www.apache.org/licenses/LICENSE-2.0" },
];

static WHISPER_MIT_ONLY_LICENCES: &[LicenceLabel] =
    &[LicenceLabel { covers: "weights", name: "MIT", stated_by: "OpenAI", url: "https://github.com/openai/whisper/blob/main/LICENSE" }];

static DISTIL_WHISPER_LICENCES: &[LicenceLabel] = &[LicenceLabel {
    covers: "weights",
    name: "MIT",
    stated_by: "Hugging Face (Distil-Whisper)",
    url: "https://github.com/huggingface/distil-whisper/blob/main/LICENSE",
}];

static SILERO_LICENCES: &[LicenceLabel] =
    &[LicenceLabel { covers: "weights", name: "MIT", stated_by: "Silero Team", url: "https://github.com/snakers4/silero-vad/blob/master/LICENSE" }];

static QWEN_APACHE_LICENCES: &[LicenceLabel] =
    &[LicenceLabel { covers: "weights", name: "Apache-2.0", stated_by: "Alibaba Qwen", url: "https://www.apache.org/licenses/LICENSE-2.0" }];

static SPEECHBRAIN_APACHE_LICENCES: &[LicenceLabel] =
    &[LicenceLabel { covers: "weights", name: "Apache-2.0", stated_by: "SpeechBrain", url: "https://www.apache.org/licenses/LICENSE-2.0" }];

/// The licences to disclose for catalogue model `m`.
pub fn licences(m: &ModelInfo) -> &'static [LicenceLabel] {
    match (m.author, m.spdx_license) {
        ("OpenAI", "MIT") => WHISPER_MIT_ONLY_LICENCES,
        ("OpenAI", _) => WHISPER_LICENCES,
        ("Hugging Face (Distil-Whisper)", _) => DISTIL_WHISPER_LICENCES,
        ("Silero Team", _) => SILERO_LICENCES,
        ("Qwen", _) => QWEN_APACHE_LICENCES,
        ("SpeechBrain", _) => SPEECHBRAIN_APACHE_LICENCES,
        _ => &[],
    }
}

/// The hidden file craft-asr takes its install lock on, and the provenance sidecar it writes.
const LOCK: &str = ".craft-asr-install.lock";

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && !name.contains(['/', '\\'])
        && !matches!(name, "." | "..")
        && Path::new(name).components().count() == 1
        && Path::new(name).file_name().is_some_and(|part| part == name)
}

/// A temporary file a download of `name` writes: `.<name>.<pid>.<n>.part`, as craft-asr names
/// them (one a stopped or crashed download can leave behind).
fn is_part_of(file: &str, name: &str) -> bool {
    file.strip_prefix('.').and_then(|f| f.strip_prefix(name)).and_then(|f| f.strip_prefix('.')).is_some_and(|f| f.ends_with(".part"))
}

/// The paths in `m`'s folder that are the model's own: its files, temporary files of their
/// downloads, craft-asr's provenance sidecar and its install lock. Nothing else in the folder.
fn own_paths(dir: &Path, m: &ModelInfo) -> std::io::Result<Vec<std::path::PathBuf>> {
    let names: Vec<&str> = m.files.iter().map(|f| f.name).filter(|n| valid_name(n)).collect();
    let mut out: Vec<std::path::PathBuf> = names.iter().map(|n| dir.join(n)).collect();
    out.push(dir.join(craft_asr::SIDECAR));
    out.push(dir.join(LOCK));
    match std::fs::read_dir(dir) {
        Ok(entries) => {
            for entry in entries {
                let file = entry?.file_name();
                let file = file.to_string_lossy();
                if names.iter().any(|n| is_part_of(&file, n)) {
                    out.push(dir.join(&*file));
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    Ok(out)
}

/// `m`'s bytes on disk (files of the right size, not checksummed) and whether every file is there.
/// A symbolic link is not counted as downloaded, as [`remove`] sees it.
pub fn present(models_dir: &Path, m: &ModelInfo) -> (u64, bool) {
    let d = model_dir(models_dir, m);
    let sizes: Vec<Option<u64>> = m
        .files
        .iter()
        .map(|f| std::fs::symlink_metadata(d.join(f.name)).ok().filter(|md| md.is_file() && md.len() == f.size && valid_name(f.name)).map(|md| md.len()))
        .collect();
    (sizes.iter().flatten().sum(), sizes.iter().all(Option::is_some))
}

/// What [`remove`] would delete: the bytes of `m`'s own files on disk (any size, unchecked), and
/// whether there is anything at all, symbolic links included.
pub fn leftovers(models_dir: &Path, m: &ModelInfo) -> (u64, bool) {
    let d = model_dir(models_dir, m);
    let (mut bytes, mut any) = (0, false);
    for path in own_paths(&d, m).unwrap_or_default() {
        match std::fs::symlink_metadata(&path) {
            Ok(md) if md.is_file() => {
                bytes += md.len();
                any = true;
            }
            Ok(md) if md.file_type().is_symlink() => any = true,
            _ => {}
        }
    }
    (bytes, any)
}

/// Delete `m`'s own files (see [`leftovers`]), then its folder when nothing else is in it. Never
/// the folder as a whole; a symbolic link in a file's place is removed, never the file it points
/// to. Returns the bytes freed.
pub fn remove(models_dir: &Path, m: &ModelInfo) -> std::io::Result<u64> {
    let d = model_dir(models_dir, m);
    let mut freed = 0;
    for path in own_paths(&d, m)? {
        match std::fs::symlink_metadata(&path) {
            Ok(md) if md.is_file() => {
                std::fs::remove_file(&path)?;
                freed += md.len();
            }
            // the link goes; what it points to stays, so nothing is freed here
            Ok(md) if md.file_type().is_symlink() => std::fs::remove_file(&path)?,
            // a folder by that name is not ours to delete
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            // unreadable (no permission): say so rather than report the files removed
            Err(e) => return Err(e),
        }
    }
    // only succeeds when empty: anything the person put there stays
    let _ = std::fs::remove_dir(&d);
    Ok(freed)
}

/// Download catalogue model `m` into its folder through craft-asr's verified downloader,
/// reporting bytes to `prog` as they arrive and stopping when `prog.cancel` is set. The download
/// job is the consent: the notice (or the agent) showed the size, source and licences first.
#[cfg(feature = "speech-download")]
pub(crate) fn fetch(models_dir: &Path, m: &ModelInfo, prog: &filmcraft_export::Progress) -> std::result::Result<(), String> {
    use std::sync::atomic::Ordering;
    let manifest = m.manifest();
    let mut consent = craft_asr::Consent::new();
    consent.accept(&manifest).map_err(|e| format!("download: {e}"))?;
    let transport = Progressive { inner: craft_asr::HttpTransport::new(), prog, base: std::cell::Cell::new(0) };
    let mut progress = |done: u64, total: u64| {
        transport.base.set(done);
        prog.done.store(done, Ordering::Relaxed);
        prog.total.store(total, Ordering::Relaxed);
    };
    match craft_asr::download_with(&consent, &manifest, &model_dir(models_dir, m), &transport, &mut progress) {
        Ok(()) => Ok(()),
        Err(_) if prog.cancel.load(Ordering::Relaxed) => Err(craft_asr::transcribe::SpeechError::Cancelled.to_string()),
        Err(e) => Err(craft_asr::transcribe::SpeechError::Download(e.to_string()).to_string()),
    }
}

/// craft-asr's HTTPS transport with byte progress and Cancel: craft-asr reports whole files only
/// and has no cancel, so the body is counted, and refused once Cancel is pressed, as it is written.
/// craft-asr then removes the temporary file and returns, and nothing is installed.
#[cfg(feature = "speech-download")]
struct Progressive<'a> {
    inner: craft_asr::HttpTransport,
    prog: &'a filmcraft_export::Progress,
    /// Bytes of the files before this one.
    base: std::cell::Cell<u64>,
}

#[cfg(feature = "speech-download")]
impl craft_asr::Transport for Progressive<'_> {
    fn fetch(&self, url: &str, sink: &mut dyn std::io::Write) -> std::result::Result<(), craft_asr::TransportError> {
        use std::sync::atomic::Ordering;
        if self.prog.cancel.load(Ordering::Relaxed) {
            return Err(craft_asr::TransportError::new("stopped"));
        }
        let file = url.rsplit('/').next().unwrap_or(url);
        *self.prog.status.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = format!("Downloading {file}");
        let mut counted = Counted { sink, prog: self.prog, base: self.base.get(), written: 0 };
        self.inner.fetch(url, &mut counted)
    }
}

#[cfg(feature = "speech-download")]
struct Counted<'a, 'b> {
    sink: &'b mut dyn std::io::Write,
    prog: &'a filmcraft_export::Progress,
    base: u64,
    written: u64,
}

#[cfg(feature = "speech-download")]
impl std::io::Write for Counted<'_, '_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        use std::sync::atomic::Ordering;
        if self.prog.cancel.load(Ordering::Relaxed) {
            return Err(std::io::Error::other("stopped"));
        }
        let n = self.sink.write(buf)?;
        self.written = self.written.saturating_add(n as u64);
        self.prog.done.store(self.base.saturating_add(self.written), Ordering::Relaxed);
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.sink.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use craft_asr::transcribe::models::ModelFile;

    static FILES: &[ModelFile] = &[ModelFile { name: "tiny.bin", url: "https://example.invalid/tiny.bin", sha256: "", size: 3 }];

    fn model(id: &'static str) -> ModelInfo {
        ModelInfo {
            id,
            name: "test",
            multilingual: false,
            description: "",
            license: "",
            license_url: "",
            spdx_license: "MIT",
            author: "",
            source: "",
            repo: "",
            revision: "",
            role: craft_asr::transcribe::models::ModelRole::Asr,
            resources: craft_asr::transcribe::models::ModelResources::default(),
            files: FILES,
        }
    }

    #[test]
    fn remove_deletes_only_the_models_own_files() {
        let model = model("remove-test");
        let root = tempfile::tempdir().unwrap();
        let directory = model_dir(root.path(), &model);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("tiny.bin"), b"abc").unwrap();
        std::fs::write(directory.join(".tiny.bin.123.0.part"), b"ab").unwrap();
        std::fs::write(directory.join(craft_asr::SIDECAR), b"{}").unwrap();
        std::fs::write(directory.join(LOCK), b"").unwrap();
        std::fs::write(directory.join("notes.txt"), b"mine").unwrap();
        std::fs::write(directory.join(".other.bin.1.0.part"), b"theirs").unwrap();
        assert_eq!(present(root.path(), &model), (3, true));
        assert_eq!(remove(root.path(), &model).unwrap(), 7);
        assert_eq!(present(root.path(), &model), (0, false));
        assert!(directory.join("notes.txt").exists(), "a file the person added stays, and so does its folder");
        assert!(directory.join(".other.bin.1.0.part").exists(), "a temporary file of another name is not this model's");
        std::fs::remove_file(directory.join("notes.txt")).unwrap();
        std::fs::remove_file(directory.join(".other.bin.1.0.part")).unwrap();
        assert_eq!(remove(root.path(), &model).unwrap(), 0);
        assert!(!directory.exists(), "an empty folder goes");
    }

    /// A download stopped part way leaves only a temporary file: nothing counts as downloaded, but
    /// there is something to remove, and Remove takes it.
    #[test]
    fn a_partial_download_is_left_over_until_removed() {
        let model = model("partial-test");
        let root = tempfile::tempdir().unwrap();
        let directory = model_dir(root.path(), &model);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join(".tiny.bin.99.3.part"), b"ab").unwrap();
        assert_eq!(present(root.path(), &model), (0, false));
        let (bytes, any) = leftovers(root.path(), &model);
        assert!(any && bytes > 0, "the partial file is there to remove");
        assert_eq!(remove(root.path(), &model).unwrap(), bytes, "Remove frees what was left over");
        assert_eq!(leftovers(root.path(), &model), (0, false));
    }

    /// A model folder that can't be read: Remove reports it instead of claiming the files went.
    #[cfg(unix)]
    #[test]
    fn remove_reports_a_folder_it_cannot_read() {
        use std::os::unix::fs::PermissionsExt;
        let model = model("locked-test");
        let root = tempfile::tempdir().unwrap();
        let directory = model_dir(root.path(), &model);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("tiny.bin"), b"abc").unwrap();
        // a file of the person's own keeps the folder, so its permissions can be restored even
        // when root removes the model file anyway
        std::fs::write(directory.join("keep.txt"), b"mine").unwrap();
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o000)).unwrap();
        // root reads it anyway: then there is no failure to see
        let readable = std::fs::symlink_metadata(directory.join("tiny.bin")).is_ok();
        let r = remove(root.path(), &model);
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o755)).unwrap();
        if !readable {
            assert!(r.is_err(), "an unreadable folder is an error, not a success: {r:?}");
            assert!(directory.join("tiny.bin").exists(), "and the file is still there");
        }
    }

    /// A model file kept elsewhere through a symbolic link: Remove takes the link, never the file
    /// it points to, and a link does not count as downloaded.
    #[cfg(unix)]
    #[test]
    fn remove_takes_a_link_but_not_its_target() {
        let model = model("link-test");
        let root = tempfile::tempdir().unwrap();
        let elsewhere = root.path().join("elsewhere.bin");
        std::fs::write(&elsewhere, b"abc").unwrap();
        let directory = model_dir(root.path(), &model);
        std::fs::create_dir_all(&directory).unwrap();
        std::os::unix::fs::symlink(&elsewhere, directory.join("tiny.bin")).unwrap();
        assert!(!present(root.path(), &model).1);
        assert_eq!(remove(root.path(), &model).unwrap(), 0);
        assert!(std::fs::symlink_metadata(directory.join("tiny.bin")).is_err(), "the link went");
        assert!(elsewhere.exists(), "its target stayed");
    }
}
