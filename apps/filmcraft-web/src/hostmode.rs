//! The pure message rules of the host bridge ([`crate::host`]), testable without a browser.
//! Which pages host the app is `craft-web-host`'s. Pure, so it is tested natively in
//! `tests/it/hostmode.rs`.

/// Whether a written file becomes the document's file (`filmcraft:save` with `saveAs: true`):
/// a write the session adopted as its project path that the host did not already have as the
/// document.
pub fn is_save_as(write: &str, host_document: Option<&str>, project_path: Option<&str>) -> bool {
    host_document != Some(write) && project_path == Some(write)
}

/// Keep the extra allocation for one host message bounded even for a large project.
pub const MAX_REQUEST_FILES: usize = 4096;

/// Missing originals from the open session (id, file path, made offline on purpose).
/// Only the host's project is involved. Never copy a directory name into the message.
pub fn media_request<'a>(missing: impl IntoIterator<Item = (u64, &'a str, bool)>) -> (Vec<(u64, &'a str)>, bool) {
    let mut files = Vec::new();
    let mut incomplete = false;
    for (id, path, offline) in missing {
        if offline {
            continue;
        }
        if files.len() == MAX_REQUEST_FILES {
            incomplete = true;
            break;
        }
        let name = path.rsplit(['/', '\\']).next().unwrap_or_default();
        if matches!(name, "" | "." | "..") || name.len() > 255 || name.chars().any(char::is_control) {
            incomplete = true;
            continue;
        }
        files.push((id, name));
    }
    (files, incomplete)
}
