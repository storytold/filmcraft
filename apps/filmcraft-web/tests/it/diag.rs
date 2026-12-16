//! The pure diagnostics helpers, run natively (the crate itself is wasm32-only): the web
//! diagnostics never repeat a user file name, a virtual path or a browser exception message, while
//! keeping the operation, the offset and a safe error name.

#[path = "../../src/diag.rs"]
mod rules;

use rules::{bounded_label, io_failure, js_failure};

#[test]
fn error_labels_are_bounded() {
    assert_eq!(bounded_label(Some("QuotaExceededError")), "QuotaExceededError");
    assert_eq!(bounded_label(Some("/files/holiday.mp4")), "unknown");
    assert_eq!(bounded_label(Some(&"A".repeat(100))), "unknown");
    assert_eq!(bounded_label(None), "unknown");
    // only the standard categories are named; an identifier-like custom name is not
    for name in ["NotFoundError", "InvalidStateError", "NotSupportedError", "TypeError", "RangeError", "Error"] {
        assert_eq!(bounded_label(Some(name)), name);
    }
    for name in ["WidgetError", "PreviewTileError", "notfounderror", "MyCustomFailure"] {
        assert_eq!(bounded_label(Some(name)), "unknown", "{name}");
    }
}

/// The blob's file keeps the user's name (picks, drops and Locate register `File.name()`); what
/// keeps the name private is that the diagnostics about the blob never carry it.
#[test]
fn blob_names_do_not_carry_the_user_filename() {
    for name in ["Holiday Beach 2024.MP4", "secret", "a.b_c_d.mov", "x.not an ext", "trailing."] {
        let path = format!("/files/{name}");
        let read = std::io::Error::new(std::io::ErrorKind::NotFound, format!("{path}: not found"));
        let lines = [
            io_failure("prewarm: reading the head", &read),
            js_failure("creating a blob from memory", Some(name)),
            js_failure("keeping media in OPFS", Some(&path)),
        ];
        for line in lines {
            assert!(!line.contains(name) && !line.contains("/files"), "{line}");
        }
    }
}

/// What a browser call can reject with: an error object's `name` (absent for a thrown string) and
/// a message the browser may have filled with the file's name or path.
struct MockJsError {
    name: Option<String>,
    message: String,
}

fn rejected(name: Option<&str>, message: &str) -> MockJsError {
    MockJsError { name: name.map(str::to_owned), message: message.to_owned() }
}

const FILE: &str = "clip_0001.mov";

#[test]
fn browser_errors_are_reported_by_operation_and_safe_name_only() {
    let long_name = format!("{}{FILE}Error", "x".repeat(48)).replace(['_', '.'], "");
    let producers = [
        // a DOMException: its name is a safe, helpful category
        rejected(Some("NotAllowedError"), "The request is not allowed: /files/clip_0001.mov"),
        // error objects whose name was set to the file's name or path, or is too long to be a category
        rejected(Some(FILE), FILE),
        rejected(Some("/files/clip_0001.mov"), "no access to /files/clip_0001.mov"),
        rejected(Some(&long_name), "clip_0001.mov is locked"),
        // a thrown string: no name at all
        rejected(None, "media/clip_0001.mov could not be stored"),
    ];
    for e in &producers {
        let line = js_failure("OPFS write", e.name.as_deref());
        assert!(line.starts_with("OPFS write"), "{line}");
        assert!(!line.contains("clip") && !line.contains(&e.message), "{line}");
        assert!(!line.contains("/files") && !line.contains("media/"), "{line}");
    }
    assert!(js_failure("OPFS open", producers[0].name.as_deref()).contains("NotAllowedError"));
    assert!(js_failure("WebCodecs decoder close", Some("TypeError")).contains("TypeError"));
}

#[test]
fn media_read_errors_keep_the_offset_but_not_the_path() {
    let e = std::io::Error::new(std::io::ErrorKind::NotFound, format!("/files/{FILE}: not found"));
    let line = io_failure(&format!("prewarm: reading the box header at {}", 4096), &e);
    assert!(line.contains("4096") && line.contains("NotFound"), "{line}");
    assert!(!line.contains(FILE) && !line.contains("/files"), "{line}");
}
