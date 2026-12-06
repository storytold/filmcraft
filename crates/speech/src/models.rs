//! The speech model catalogue and the model store.
//!
//! Models are downloaded on first use, after the user confirms (the dialog shows the size, the
//! source URL and the licence), into `<data dir>/models/<id>/`. They are never bundled with
//! FilmCraft or committed to the repository. Every file is pinned to a Hugging Face revision of
//! OpenAI's own repositories and checked against its SHA-256 before it is used.
//!
//! Licences are disclosed, not cleared: each model lists the terms its publishers state, with
//! links ([`ModelInfo::licences`]). OpenAI states MIT for the Whisper code and weights
//! (<https://github.com/openai/whisper/blob/main/LICENSE>); the safetensors files in OpenAI's
//! Hugging Face repositories are labelled Apache-2.0. The person reads them and decides.
//!
//! shortcut: this catalogue is app-private and hard-codes model ids and addresses. The upgrade is
//! the shared AI layer (storytold/craft-ai-integrations): a person picks a speech model once under
//! the `audio.transcribe` capability, the downloader goes through its guarded resolver, and model
//! folders are shared between Craft apps. That layer cannot run speech yet.

use std::path::{Path, PathBuf};

use serde::Serialize;
use sha2::Digest;

/// One file of a model.
#[derive(Clone, Copy, Debug, Serialize)]
pub struct ModelFile {
    pub name: &'static str,
    pub url: &'static str,
    pub sha256: &'static str,
    pub size: u64,
}

/// A licence a publisher states for part of a model, shown as disclosure with a link.
#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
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

/// A downloadable speech model.
#[derive(Clone, Copy, Debug, Serialize)]
pub struct ModelInfo {
    pub id: &'static str,
    pub name: &'static str,
    /// Recognises languages other than English (and detects the language).
    pub multilingual: bool,
    pub description: &'static str,
    /// A one-line summary of [`Self::licences`].
    pub license: &'static str,
    pub license_url: &'static str,
    /// Every licence its publishers state, each with its terms.
    pub licences: &'static [LicenceLabel],
    pub author: &'static str,
    /// Human-readable source page.
    pub source: &'static str,
    pub files: &'static [ModelFile],
}

impl ModelInfo {
    pub fn size(&self) -> u64 {
        self.files.iter().map(|f| f.size).sum()
    }
}

const LICENSE: &str = "MIT (OpenAI Whisper weights); Hugging Face conversion: Apache-2.0";
const LICENSE_URL: &str = "https://github.com/openai/whisper/blob/main/LICENSE";
const AUTHOR: &str = "OpenAI";
static WHISPER_LICENCES: &[LicenceLabel] = &[
    LicenceLabel { covers: "weights", name: "MIT", stated_by: "OpenAI", url: LICENSE_URL },
    LicenceLabel { covers: "files", name: "Apache-2.0", stated_by: "Hugging Face", url: "https://www.apache.org/licenses/LICENSE-2.0" },
];

macro_rules! hf {
    ($repo:literal, $rev:literal, $name:literal, $sha:literal, $size:expr) => {
        ModelFile { name: $name, url: concat!("https://huggingface.co/openai/", $repo, "/resolve/", $rev, "/", $name), sha256: $sha, size: $size }
    };
}

const TOKENIZER_MULTI: &str = "27fc476bfe7f17299480be2273fc0608e4d5a99aba2ab5dec5374b4482d1a566";

static CATALOGUE: &[ModelInfo] = &[
    ModelInfo {
        id: "whisper-tiny",
        name: "Whisper tiny (multilingual)",
        multilingual: true,
        description: "39 M parameters. Fastest; fine for clear speech, rough on noisy audio.",
        license: LICENSE,
        license_url: LICENSE_URL,
        licences: WHISPER_LICENCES,
        author: AUTHOR,
        source: "https://huggingface.co/openai/whisper-tiny",
        files: &[
            hf!(
                "whisper-tiny",
                "169d4a4341b33bc18d8881c4b69c2e104e1cc0af",
                "config.json",
                "ffdccec4f3211f4c63310f2b7098f309fe70f3952cedc5e4d11e43f5b2379b98",
                1983
            ),
            hf!(
                "whisper-tiny",
                "169d4a4341b33bc18d8881c4b69c2e104e1cc0af",
                "generation_config.json",
                "a5d5325911f16e74001a72fa13d6e208eee51548f994646de1f4b4cc8b35b512",
                3747
            ),
            hf!(
                "whisper-tiny",
                "169d4a4341b33bc18d8881c4b69c2e104e1cc0af",
                "tokenizer.json",
                "27fc476bfe7f17299480be2273fc0608e4d5a99aba2ab5dec5374b4482d1a566",
                2480466
            ),
            hf!(
                "whisper-tiny",
                "169d4a4341b33bc18d8881c4b69c2e104e1cc0af",
                "model.safetensors",
                "7ebd0e69e78190ffe1438491fa05cc1f5c1aa3a4c4db3bc1723adbb551ea2395",
                151061672
            ),
        ],
    },
    ModelInfo {
        id: "whisper-base",
        name: "Whisper base (multilingual)",
        multilingual: true,
        description: "74 M parameters. The default: a good balance of speed and accuracy.",
        license: LICENSE,
        license_url: LICENSE_URL,
        licences: WHISPER_LICENCES,
        author: AUTHOR,
        source: "https://huggingface.co/openai/whisper-base",
        files: &[
            hf!(
                "whisper-base",
                "e37978b90ca9030d5170a5c07aadb050351a65bb",
                "config.json",
                "a153c53883a6799b6f056b4a8d1a515c9926d03994682ba88a7616618d7da0c1",
                1983
            ),
            hf!(
                "whisper-base",
                "e37978b90ca9030d5170a5c07aadb050351a65bb",
                "generation_config.json",
                "444b3f636d2fff89dd9ecf549e2a085b61f7ff0fa0246d4628bac6a3b8cc9ba4",
                3807
            ),
            hf!(
                "whisper-base",
                "e37978b90ca9030d5170a5c07aadb050351a65bb",
                "tokenizer.json",
                "27fc476bfe7f17299480be2273fc0608e4d5a99aba2ab5dec5374b4482d1a566",
                2480466
            ),
            hf!(
                "whisper-base",
                "e37978b90ca9030d5170a5c07aadb050351a65bb",
                "model.safetensors",
                "07cadb9f25677c8d50df603e66a98fbd842cce45047139baeb16e6219a1e807b",
                290403936
            ),
        ],
    },
    ModelInfo {
        id: "whisper-small",
        name: "Whisper small (multilingual)",
        multilingual: true,
        description: "244 M parameters. Most accurate here; about 4× slower than base.",
        license: LICENSE,
        license_url: LICENSE_URL,
        licences: WHISPER_LICENCES,
        author: AUTHOR,
        source: "https://huggingface.co/openai/whisper-small",
        files: &[
            hf!(
                "whisper-small",
                "973afd24965f72e36ca33b3055d56a652f456b4d",
                "config.json",
                "e6a2b489da1b5aed65a8eb8d1e7466fa867ad5643a8bc138ba708bd56b2875c4",
                1967
            ),
            hf!(
                "whisper-small",
                "973afd24965f72e36ca33b3055d56a652f456b4d",
                "generation_config.json",
                "71565b8ef50d0bf7a1193ed4bbed195b94e70c18894d81bba2f1233dcec3ab53",
                3868
            ),
            hf!(
                "whisper-small",
                "973afd24965f72e36ca33b3055d56a652f456b4d",
                "tokenizer.json",
                "27fc476bfe7f17299480be2273fc0608e4d5a99aba2ab5dec5374b4482d1a566",
                2480466
            ),
            hf!(
                "whisper-small",
                "973afd24965f72e36ca33b3055d56a652f456b4d",
                "model.safetensors",
                "1d7734884874f1a1513ed9aa760a4f8e97aaa02fd6d93a3a85d27b2ae9ca596b",
                966995080
            ),
        ],
    },
];

/// The default model.
pub const DEFAULT_MODEL: &str = "whisper-base";

pub fn catalogue() -> &'static [ModelInfo] {
    CATALOGUE
}

pub fn find(id: &str) -> Option<&'static ModelInfo> {
    CATALOGUE.iter().find(|m| m.id == id)
}

/// Where model `m` lives under `models_dir`.
pub fn model_dir(models_dir: &Path, m: &ModelInfo) -> PathBuf {
    models_dir.join(m.id)
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && !name.contains(['/', '\\'])
        && !matches!(name, "." | "..")
        && Path::new(name).components().count() == 1
        && Path::new(name).file_name().is_some_and(|part| part == name)
}

fn valid_file(path: &Path, file: &ModelFile) -> bool {
    if !valid_name(file.name) || !std::fs::metadata(path).is_ok_and(|metadata| metadata.is_file() && metadata.len() == file.size) {
        return false;
    }
    let Ok(mut input) = std::fs::File::open(path) else { return false };
    let mut hasher = sha2::Sha256::new();
    if std::io::copy(&mut input, &mut hasher).is_err() {
        return false;
    }
    format!("{:x}", hasher.finalize()).eq_ignore_ascii_case(file.sha256)
}

/// All files present and matching their pinned size and SHA-256.
pub fn installed(models_dir: &Path, m: &ModelInfo) -> bool {
    let d = model_dir(models_dir, m);
    m.files.iter().all(|f| valid_file(&d.join(f.name), f))
}

/// Bytes still to download for `m` (files already present are skipped).
pub fn missing_bytes(models_dir: &Path, m: &ModelInfo) -> u64 {
    let d = model_dir(models_dir, m);
    m.files.iter().filter(|f| !valid_file(&d.join(f.name), f)).map(|f| f.size).sum()
}

/// Bytes of `m` on disk, counting only files of the expected size (no checksum, so it is cheap
/// enough to show in a dialog), and whether every file is there.
pub fn present(models_dir: &Path, m: &ModelInfo) -> (u64, bool) {
    let d = model_dir(models_dir, m);
    let sizes: Vec<Option<u64>> = m
        .files
        .iter()
        // `symlink_metadata`, as `remove` sees them: a link is not counted as downloaded here
        .map(|f| std::fs::symlink_metadata(d.join(f.name)).ok().filter(|md| md.is_file() && md.len() == f.size && valid_name(f.name)).map(|md| md.len()))
        .collect();
    (sizes.iter().flatten().sum(), sizes.iter().all(Option::is_some))
}

/// What [`remove`] would delete: the bytes of `m`'s files and `.part` files on disk (any size,
/// unchecked), and whether there is anything at all, symbolic links included.
pub fn leftovers(models_dir: &Path, m: &ModelInfo) -> (u64, bool) {
    let d = model_dir(models_dir, m);
    let (mut bytes, mut any) = (0, false);
    for f in m.files.iter().filter(|f| valid_name(f.name)) {
        for path in [d.join(f.name), d.join(format!("{}.part", f.name))] {
            match std::fs::symlink_metadata(&path) {
                Ok(md) if md.is_file() => {
                    bytes += md.len();
                    any = true;
                }
                Ok(md) if md.file_type().is_symlink() => any = true,
                _ => {}
            }
        }
    }
    (bytes, any)
}

/// Delete the downloaded files of `m` (and any `.part` left by a stopped download), then its
/// folder when nothing else is in it. Only the catalogue's own file names are touched, never the
/// folder as a whole; a symbolic link in their place is removed, never the file it points to.
/// Returns the bytes freed.
pub fn remove(models_dir: &Path, m: &ModelInfo) -> std::io::Result<u64> {
    let d = model_dir(models_dir, m);
    let mut freed = 0;
    for f in m.files.iter().filter(|f| valid_name(f.name)) {
        for path in [d.join(f.name), d.join(format!("{}.part", f.name))] {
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
    }
    // only succeeds when empty: anything the person put there stays
    let _ = std::fs::remove_dir(&d);
    Ok(freed)
}

/// The tokenizer shared by the multilingual models has one checksum.
pub fn shared_tokenizer_sha() -> &'static str {
    TOKENIZER_MULTI
}

/// Download progress: `(bytes done, bytes total, file)`; return false to cancel.
#[cfg(feature = "download")]
pub type DownloadProgress<'a> = &'a mut dyn FnMut(u64, u64, &str) -> bool;

/// Download the missing files of `m` into `models_dir/<id>/`: each file streams into `<name>.part`,
/// its SHA-256 is checked, then it is renamed into place. A wrong checksum deletes the part file
/// and fails. Pure Rust TLS (rustls + RustCrypto) with the operating system's certificate
/// verifier.
#[cfg(feature = "download")]
pub fn download(models_dir: &Path, m: &ModelInfo, progress: DownloadProgress) -> Result<(), crate::SpeechError> {
    download_files(&model_dir(models_dir, m), m.files, progress)
}

/// [`download`] for any pinned file list (the neural voices use it too): missing files of
/// `files` go into `dir`, each verified against its SHA-256 and size before it is renamed into
/// place.
#[cfg(feature = "download")]
pub fn download_files(dir: &Path, files: &[ModelFile], progress: DownloadProgress) -> Result<(), crate::SpeechError> {
    use crate::SpeechError;
    use std::io::{Read, Write};
    if let Some(file) = files.iter().find(|file| !valid_name(file.name)) {
        return Err(SpeechError::Download(format!("invalid model artifact name: {:?}", file.name)));
    }
    std::fs::create_dir_all(dir)?;
    let total: u64 = files.iter().filter(|f| !valid_file(&dir.join(f.name), f)).map(|f| f.size).sum();
    let agent = agent();
    let mut done = 0u64;
    for f in files {
        let dest = dir.join(f.name);
        if valid_file(&dest, f) {
            continue;
        }
        let part = dir.join(format!("{}.part", f.name));
        let resp = agent.get(f.url).call().map_err(|e| SpeechError::Download(format!("{}: {e}", f.url)))?;
        let mut body = resp.into_body();
        let mut reader = body.as_reader();
        let mut out = std::io::BufWriter::new(std::fs::File::create(&part)?);
        let mut hasher = sha2::Sha256::new();
        let mut buf = vec![0u8; 1 << 20];
        let mut got = 0u64;
        loop {
            let n = reader.read(&mut buf).map_err(|e| SpeechError::Download(format!("{}: {e}", f.name)))?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            out.write_all(&buf[..n])?;
            got += n as u64;
            if !progress(done + got, total, f.name) {
                drop(out);
                let _ = std::fs::remove_file(&part);
                return Err(SpeechError::Cancelled);
            }
        }
        out.flush()?;
        drop(out);
        let sha: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
        if sha != f.sha256 || got != f.size {
            let _ = std::fs::remove_file(&part);
            return Err(SpeechError::Download(format!("{}: checksum mismatch (got {sha}, {got} bytes; expected {}, {} bytes)", f.name, f.sha256, f.size)));
        }
        std::fs::rename(&part, &dest)?;
        done += f.size;
    }
    Ok(())
}

#[cfg(feature = "download")]
fn agent() -> ureq::Agent {
    let provider = std::sync::Arc::new(rustls_rustcrypto::provider());
    ureq::Agent::config_builder()
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .provider(ureq::tls::TlsProvider::Rustls)
                .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                .unversioned_rustls_crypto_provider(provider)
                .build(),
        )
        .timeout_connect(Some(std::time::Duration::from_secs(30)))
        // a stalled connection ends the download instead of hanging it: the worker only sees
        // Cancel between reads, and a model being downloaded can't be downloaded again or removed
        .timeout_per_read(Some(std::time::Duration::from_secs(60)))
        .build()
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalogue_is_pinned_and_checksummed() {
        assert!(find(DEFAULT_MODEL).is_some());
        for m in catalogue() {
            assert!(m.size() > 100_000_000, "{}", m.id);
            for f in m.files {
                assert!(f.url.starts_with("https://huggingface.co/openai/whisper-"), "{}", f.url);
                assert!(f.url.contains("/resolve/") && f.url.ends_with(f.name));
                assert_eq!(f.sha256.len(), 64);
                assert!(f.sha256.bytes().all(|b| b.is_ascii_hexdigit()));
                if f.name == "tokenizer.json" {
                    assert_eq!(f.sha256, shared_tokenizer_sha());
                }
            }
        }
    }

    #[test]
    fn installed_checks_sizes() {
        let dir = std::env::temp_dir().join(format!("filmcraft-speech-models-{}", std::process::id()));
        let m = find("whisper-tiny").unwrap();
        assert!(!installed(&dir, m));
        assert_eq!(missing_bytes(&dir, m), m.size());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn artifact_names_stay_inside_the_model_directory() {
        for name in ["../escape", "/tmp/escape", r"..\escape", r"C:\escape", "", ".", ".."] {
            assert!(!valid_name(name), "accepted {name:?}");
        }
        assert!(valid_name("model.safetensors"));
    }

    #[test]
    fn remove_deletes_only_the_models_own_files() {
        static FILES: &[ModelFile] = &[ModelFile { name: "tiny.bin", url: "https://example.invalid/tiny.bin", sha256: "", size: 3 }];
        let model = ModelInfo {
            id: "remove-test",
            name: "remove test",
            multilingual: false,
            description: "",
            license: "",
            license_url: "",
            licences: &[],
            author: "",
            source: "",
            files: FILES,
        };
        let root = tempfile::tempdir().unwrap();
        let directory = model_dir(root.path(), &model);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("tiny.bin"), b"abc").unwrap();
        std::fs::write(directory.join("tiny.bin.part"), b"ab").unwrap();
        std::fs::write(directory.join("notes.txt"), b"mine").unwrap();
        assert_eq!(present(root.path(), &model), (3, true));
        assert_eq!(remove(root.path(), &model).unwrap(), 5);
        assert_eq!(present(root.path(), &model), (0, false));
        assert!(directory.join("notes.txt").exists(), "a file the person added stays, and so does its folder");
        std::fs::remove_file(directory.join("notes.txt")).unwrap();
        assert_eq!(remove(root.path(), &model).unwrap(), 0);
        assert!(!directory.exists(), "an empty folder goes");
    }

    /// A download stopped part way leaves only `.part` files: nothing counts as downloaded, but
    /// there is something to remove, and Remove takes it.
    #[test]
    fn a_partial_download_is_left_over_until_removed() {
        static FILES: &[ModelFile] = &[ModelFile { name: "tiny.bin", url: "https://example.invalid/tiny.bin", sha256: "", size: 3 }];
        let model = ModelInfo {
            id: "partial-test",
            name: "partial test",
            multilingual: false,
            description: "",
            license: "",
            license_url: "",
            licences: &[],
            author: "",
            source: "",
            files: FILES,
        };
        let root = tempfile::tempdir().unwrap();
        let directory = model_dir(root.path(), &model);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("tiny.bin.part"), b"ab").unwrap();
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
        static FILES: &[ModelFile] = &[ModelFile { name: "tiny.bin", url: "https://example.invalid/tiny.bin", sha256: "", size: 3 }];
        let model = ModelInfo {
            id: "locked-test",
            name: "locked test",
            multilingual: false,
            description: "",
            license: "",
            license_url: "",
            licences: &[],
            author: "",
            source: "",
            files: FILES,
        };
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
        static FILES: &[ModelFile] = &[ModelFile { name: "tiny.bin", url: "https://example.invalid/tiny.bin", sha256: "", size: 3 }];
        let model = ModelInfo {
            id: "link-test",
            name: "link test",
            multilingual: false,
            description: "",
            license: "",
            license_url: "",
            licences: &[],
            author: "",
            source: "",
            files: FILES,
        };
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

    #[test]
    fn same_length_corruption_is_not_installed() {
        static FILES: &[ModelFile] = &[ModelFile {
            name: "tiny.bin",
            url: "https://example.invalid/tiny.bin",
            sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            size: 3,
        }];
        let model = ModelInfo {
            id: "integrity-test",
            name: "integrity test",
            multilingual: false,
            description: "",
            license: "",
            license_url: "",
            licences: &[],
            author: "",
            source: "",
            files: FILES,
        };
        let root = tempfile::tempdir().unwrap();
        let directory = model_dir(root.path(), &model);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("tiny.bin"), b"bad").unwrap();
        assert!(!installed(root.path(), &model));
        assert_eq!(missing_bytes(root.path(), &model), 3);
        std::fs::write(directory.join("tiny.bin"), b"abc").unwrap();
        assert!(installed(root.path(), &model));
    }
}
