//! Pure helpers that keep user file names, storage paths and browser exception messages out of
//! emitted diagnostics: a message names the operation (and an offset where it helps) and a bounded
//! error category. No browser types, so `tests/it/diag.rs` runs them natively.

/// The error categories the logged browser operations (Blob creation, OPFS, WebCodecs, canvas
/// readback) reject with: JavaScript's built-in error types and the standard `DOMException` names.
const KNOWN_ERRORS: &[&str] = &[
    // JavaScript built-ins
    "Error",
    "TypeError",
    "RangeError",
    "SyntaxError",
    "ReferenceError",
    // DOMException names
    "AbortError",
    "DataError",
    "EncodingError",
    "IndexSizeError",
    "InvalidModificationError",
    "InvalidStateError",
    "NoModificationAllowedError",
    "NotAllowedError",
    "NotFoundError",
    "NotReadableError",
    "NotSupportedError",
    "OperationError",
    "QuotaExceededError",
    "SecurityError",
    "TimeoutError",
    "TypeMismatchError",
    "UnknownError",
];

/// A JS error's `name` when it is one of the standard categories in [`KNOWN_ERRORS`], else a fixed
/// label: a custom name is never echoed, however harmless it looks.
pub fn bounded_label(name: Option<&str>) -> &str {
    match name {
        Some(n) => KNOWN_ERRORS.iter().copied().find(|k| *k == n).unwrap_or("unknown"),
        None => "unknown",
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
