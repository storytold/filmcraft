//! The pure `saveAs` rule of the host bridge ([`crate::host`]), testable without a browser.
//! Which pages host the app is `craft-web-host`'s. Pure, so it is tested natively in
//! `tests/it/hostmode.rs`.

/// Whether a written file is a new file the document moves to (`filmcraft:save` with
/// `saveAs: true`): one that Save As wrote (`saved_as`), or the project's own file (`project_file`)
/// when the host did not already have it as the document.
pub fn is_save_as(write: &str, saved_as: bool, project_file: bool, host_document: Option<&str>) -> bool {
    saved_as || (project_file && host_document != Some(write))
}
