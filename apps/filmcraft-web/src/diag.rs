//! Pure helpers that keep user filenames and storage paths out of diagnostics (no browser types,
//! so `tests/diag.rs` runs them natively).

/// A DOMException-style name if it is short and alphanumeric, else a fixed label.
pub fn bounded_label(name: Option<&str>) -> String {
    match name {
        Some(n) if !n.is_empty() && n.len() <= 48 && n.chars().all(|c| c.is_ascii_alphanumeric()) => n.to_string(),
        _ => "unknown".to_string(),
    }
}

/// The virtual file name for a browser file: a fixed stem and only a short alphanumeric extension,
/// so the user's filename never becomes part of a path that is logged or shown in diagnostics.
pub fn blob_name(name: &str) -> String {
    let ext = name.rfind('.').map(|i| &name[i + 1..]).filter(|e| !e.is_empty() && e.len() <= 8 && e.chars().all(|c| c.is_ascii_alphanumeric()));
    match ext {
        Some(e) => format!("media.{}", e.to_ascii_lowercase()),
        None => "media".to_string(),
    }
}
