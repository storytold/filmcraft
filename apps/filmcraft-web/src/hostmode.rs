//! The pure `saveAs` rule of the host bridge ([`crate::host`]), testable without a browser.
//! Which pages host the app is `craft-web-host`'s. Pure, so it is tested natively in
//! `tests/it/hostmode.rs`.

/// Whether a written file is a new file the document moves to (`filmcraft:save` with
/// `saveAs: true`): a write the session adopted as its project path, by Save As (`saved_as`) or
/// one the host did not already have as the document.
pub fn is_save_as(write: &str, saved_as: bool, host_document: Option<&str>, project_path: Option<&str>) -> bool {
    project_path == Some(write) && (saved_as || host_document != Some(write))
}
