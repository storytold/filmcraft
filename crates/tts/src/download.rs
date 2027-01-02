//! The neural voice package's downloader (feature `download`): each missing file of
//! [`catalog::FILES`](crate::catalog::FILES) streams into `<name>.part`, its SHA-256 and size are
//! checked, then it is renamed into place. A wrong checksum deletes the part file and fails. Pure
//! Rust TLS (rustls + RustCrypto) with the operating system's certificate verifier.
//!
//! Moved unchanged from `filmcraft_speech::models::download_files` when speech-to-text moved to
//! craft-asr. craft-asr's own downloader takes Hugging Face hosts only, and the package's CMUdict
//! comes from GitHub.

use std::io::{Read, Write};
use std::path::Path;

use sha2::Digest;

use crate::catalog::ModelFile;

/// Download progress: `(bytes done, bytes total, file)`; return false to cancel.
pub type DownloadProgress<'a> = &'a mut dyn FnMut(u64, u64, &str) -> bool;

/// Why a download stopped.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum DownloadError {
    #[error("stopped")]
    Cancelled,
    #[error("download: {0}")]
    Download(String),
    #[error("{0}")]
    Io(String),
}

impl From<std::io::Error> for DownloadError {
    fn from(e: std::io::Error) -> Self {
        DownloadError::Io(e.to_string())
    }
}

/// Download the missing files of `files` into `dir`, each verified against its SHA-256 and size
/// before it is renamed into place.
pub fn download_files(dir: &Path, files: &[ModelFile], progress: DownloadProgress) -> Result<(), DownloadError> {
    if let Some(file) = files.iter().find(|file| !valid_name(file.name)) {
        return Err(DownloadError::Download(format!("invalid model artifact name: {:?}", file.name)));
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
        let resp = agent.get(f.url).call().map_err(|e| DownloadError::Download(format!("{}: {e}", f.url)))?;
        let mut body = resp.into_body();
        // a server declaring more than the pinned size is rejected before any byte is stored
        if body.content_length().is_some_and(|len| len > f.size) {
            return Err(DownloadError::Download(format!("{}: server declares more than the expected {} bytes", f.name, f.size)));
        }
        // from here on every exit path, errors included, removes the part file
        let guard = PartGuard(&part);
        // at most one byte past the pinned size is ever read, so an oversize body stops there
        let mut reader = body.as_reader().take(f.size.saturating_add(1));
        let mut out = std::io::BufWriter::new(std::fs::File::create(&part)?);
        let mut hasher = sha2::Sha256::new();
        let mut buf = vec![0u8; 1 << 20];
        let mut got = 0u64;
        loop {
            let n = reader.read(&mut buf).map_err(|e| DownloadError::Download(format!("{}: {e}", f.name)))?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            out.write_all(&buf[..n])?;
            got += n as u64;
            if got > f.size {
                return Err(DownloadError::Download(format!("{}: body is larger than the expected {} bytes", f.name, f.size)));
            }
            if !progress(done + got, total, f.name) {
                return Err(DownloadError::Cancelled);
            }
        }
        out.flush()?;
        drop(out);
        let sha: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
        if sha != f.sha256 || got != f.size {
            return Err(DownloadError::Download(format!("{}: checksum mismatch (got {sha}, {got} bytes; expected {}, {} bytes)", f.name, f.sha256, f.size)));
        }
        std::fs::rename(&part, &dest)?;
        guard.disarm();
        done += f.size;
    }
    Ok(())
}

/// Removes the `.part` file when dropped, unless the file was renamed into place.
struct PartGuard<'a>(&'a Path);

impl PartGuard<'_> {
    fn disarm(self) {
        std::mem::forget(self);
    }
}

impl Drop for PartGuard<'_> {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.0);
    }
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
        // a stalled connection ends the download instead of hanging it: the worker only sees Cancel between reads
        .timeout_per_read(Some(std::time::Duration::from_secs(60)))
        .build()
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn artifact_names_stay_inside_the_package_directory() {
        for name in ["../escape", "/tmp/escape", r"..\escape", r"C:\escape", "", ".", ".."] {
            assert!(!valid_name(name), "accepted {name:?}");
        }
        assert!(valid_name("kokoro-v1_0.pth"));
    }

    #[test]
    fn same_length_corruption_is_not_valid() {
        let file = ModelFile {
            name: "tiny.bin",
            url: "https://example.invalid/tiny.bin",
            sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            size: 3,
        };
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("tiny.bin"), b"bad").unwrap();
        assert!(!valid_file(&root.path().join("tiny.bin"), &file));
        std::fs::write(root.path().join("tiny.bin"), b"abc").unwrap();
        assert!(valid_file(&root.path().join("tiny.bin"), &file));
    }

    /// Serve one response advertising `body_len` bytes; with `abort_after` the connection drops once
    /// that many bytes are sent; with `declare` false the response carries no `Content-Length`.
    /// Returns the URL and the counter of bytes the server managed to send.
    fn serve(body_len: usize, abort_after: Option<usize>, declare: bool) -> (&'static str, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        let l = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = l.local_addr().expect("addr").port();
        let sent_total = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = sent_total.clone();
        std::thread::spawn(move || {
            let Ok((mut s, _)) = l.accept() else { return };
            let mut b = [0u8; 2048];
            let _ = s.read(&mut b);
            let length = if declare { format!("Content-Length: {body_len}\r\n") } else { String::new() };
            let _ = write!(s, "HTTP/1.1 200 OK\r\n{length}Connection: close\r\n\r\n");
            let chunk = vec![7u8; 1 << 16];
            let mut sent = 0;
            while sent < body_len {
                let n = (body_len - sent).min(chunk.len());
                if s.write_all(&chunk[..n]).is_err() {
                    break;
                }
                sent += n;
                counter.store(sent, std::sync::atomic::Ordering::SeqCst);
                if abort_after.is_some_and(|a| sent >= a) {
                    return;
                }
            }
        });
        (Box::leak(format!("http://127.0.0.1:{port}/f").into_boxed_str()), sent_total)
    }

    fn leftovers(dir: &std::path::Path) -> Vec<String> {
        std::fs::read_dir(dir).expect("read_dir").map(|e| e.expect("entry").file_name().to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn oversize_body_is_rejected_without_being_read_or_stored() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (url, _) = serve(64 << 20, None, true);
        let f = [ModelFile { name: "m.bin", url, sha256: "00", size: 1000 }];
        let mut max_seen = 0u64;
        let r = download_files(dir.path(), &f, &mut |done, _t, _n| {
            max_seen = done;
            true
        });
        assert!(r.is_err());
        assert!(max_seen <= 1001, "read {max_seen} bytes for a file pinned at 1000");
        assert!(leftovers(dir.path()).is_empty(), "{:?}", leftovers(dir.path()));
    }

    #[test]
    fn truncated_stream_leaves_no_part_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (url, _) = serve(8 << 20, Some(2 << 20), true);
        let f = [ModelFile { name: "m.bin", url, sha256: "00", size: 8 << 20 }];
        let r = download_files(dir.path(), &f, &mut |_d, _t, _n| true);
        assert!(r.is_err());
        assert!(leftovers(dir.path()).is_empty(), "{:?}", leftovers(dir.path()));
    }

    #[test]
    fn undeclared_oversize_body_is_read_only_up_to_the_pinned_size() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (url, _) = serve(64 << 20, None, false);
        let f = [ModelFile { name: "m.bin", url, sha256: "00", size: 1000 }];
        let mut max_seen = 0u64;
        let r = download_files(dir.path(), &f, &mut |done, _t, _n| {
            max_seen = done;
            true
        });
        assert!(r.is_err());
        assert!(max_seen <= 1001, "read {max_seen} bytes for a file pinned at 1000");
        assert!(leftovers(dir.path()).is_empty(), "{:?}", leftovers(dir.path()));
    }
}
