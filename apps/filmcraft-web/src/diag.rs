//! Pure helpers that keep user file names, storage paths and browser exception messages out of
//! emitted diagnostics: a message names the operation (and an offset where it helps) and a bounded
//! error category. No browser types, so `tests/it/diag.rs` runs them natively.

/// A JS error's `name` when it is a short identifier ending in `Error` (a `DOMException` name such
/// as `QuotaExceededError`, or a built-in such as `TypeError`), else a fixed label.
pub fn bounded_label(name: Option<&str>) -> &str {
    match name {
        Some(n) if n.len() <= 48 && n.ends_with("Error") && n.chars().all(|c| c.is_ascii_alphanumeric()) => n,
        _ => "unknown",
    }
}

/// `<op> failed: <ErrorName>` for a failed browser call whose error has `name`; its message, which
/// can repeat a file name or path, is never part of it.
pub fn js_failure(op: &str, error_name: Option<&str>) -> String {
    format!("{op} failed: {}", bounded_label(error_name))
}

/// `<op> failed: <kind>` for a failed read of browser-held media: the error's kind, never its text,
/// which names the virtual path.
pub fn io_failure(op: &str, e: &std::io::Error) -> String {
    format!("{op} failed: {:?}", e.kind())
}
