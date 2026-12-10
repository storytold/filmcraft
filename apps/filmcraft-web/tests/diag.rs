//! Native tests for the pure diagnostics helpers (the crate itself is wasm32-only).
#[path = "../src/diag.rs"]
mod diag;

use diag::{blob_name, bounded_label};

#[test]
fn error_labels_are_bounded() {
    assert_eq!(bounded_label(Some("QuotaExceededError")), "QuotaExceededError");
    assert_eq!(bounded_label(Some("/files/holiday.mp4")), "unknown");
    assert_eq!(bounded_label(Some(&"A".repeat(100))), "unknown");
    assert_eq!(bounded_label(None), "unknown");
}

#[test]
fn blob_names_do_not_carry_the_user_filename() {
    assert_eq!(blob_name("Holiday Beach 2024.MP4"), "media.mp4");
    assert_eq!(blob_name("secret"), "media");
    assert_eq!(blob_name("a.b/c\\d.mov"), "media.mov");
    assert_eq!(blob_name("x.not an ext"), "media");
    assert_eq!(blob_name("trailing."), "media");
}
