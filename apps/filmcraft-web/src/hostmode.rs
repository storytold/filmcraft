//! The pure `saveAs` rule of the host bridge ([`crate::host`]), testable without a browser.
//! Which pages host the app is `craft-web-host`'s. Pure, so it is tested natively in
//! `tests/it/hostmode.rs`.

/// Whether a written file becomes the document's file (`filmcraft:save` with `saveAs: true`):
/// a write the session adopted as its project path that the host did not already have as the
/// document.
pub fn is_save_as(write: &str, host_document: Option<&str>, project_path: Option<&str>) -> bool {
    host_document != Some(write) && project_path == Some(write)
}
