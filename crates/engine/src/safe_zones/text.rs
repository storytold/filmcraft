//! Checks for the untrusted text of a layout file: ids, names and labels, and the short piece of
//! it a reason shows.

/// Longest id a layout gives itself.
const MAX_ID: usize = 64;

/// Whether `text` is an id: 1 to 64 ASCII letters, digits, dots, dashes or underscores.
pub(crate) fn is_id(text: &str) -> bool {
    !text.is_empty() && text.len() <= MAX_ID && text.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Characters that hide or reorder text: refused in everything a layout shows.
fn hidden(c: char) -> bool {
    matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2069}' | '\u{FEFF}')
}

/// Refuses text longer than `max` characters or with hidden or control characters (a line break
/// only where `lines` allows it).
pub(crate) fn check_text(what: &str, text: &str, max: usize, lines: bool) -> Result<(), String> {
    if text.chars().count() > max {
        return Err(format!("{what} is longer than {max} characters"));
    }
    if text.chars().any(|c| hidden(c) || (c.is_control() && !(lines && c == '\n'))) {
        return Err(format!("{what} has hidden or control characters"));
    }
    Ok(())
}

/// A piece of untrusted text short enough to show in a reason.
pub fn short(text: &str) -> String {
    let clean: String = text.chars().filter(|c| !c.is_control() && !hidden(*c)).take(60).collect();
    if clean.chars().count() < text.chars().count() { format!("{clean}…") } else { clean }
}
