//! Selection rule for craft-fonts faces that the web (`wasm32`) build serves under `fonts/ui/`
//! instead of embedding in the `.wasm` binary. Shared by `crates/text/build.rs` and
//! `xtask/src/main.rs` via `#[path]` (no dependencies).

/// Site-relative URL prefix where the web build serves interface fallback faces.
pub const SERVED_URL: &str = "fonts/ui/";

/// Whether a craft-fonts manifest row should be served on demand under [`SERVED_URL`] on web
/// builds: Regular faces for Indic scripts and other non-CJK scripts that a browser's built-in
/// fonts may lack.
pub fn is_served_face(_family: &str, style: &str, scripts: &[&str]) -> bool {
    const SERVED_SCRIPTS: &[&str] = &[
        // Indic scripts
        "Deva", "Beng", "Guru", "Gujr", "Orya", "Taml", "Telu", "Knda", "Mlym",
        // Other UI/fallback scripts that stay small enough to fetch on demand
        "Arab", "Thai", "Laoo", "Geor", "Hebr", "Hang", "Kore", "Zsym",
    ];
    style == "Regular" && scripts.iter().any(|s| SERVED_SCRIPTS.contains(s))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_indic_and_script_fallbacks_but_not_cjk_or_bold() {
        assert!(!SERVED_URL.starts_with('/') && SERVED_URL.ends_with('/'), "URL prefix must be relative with trailing slash: {SERVED_URL}");
        for script in ["Deva", "Beng", "Guru", "Gujr", "Orya", "Taml", "Telu", "Knda", "Mlym", "Arab", "Thai", "Geor", "Hebr", "Hang", "Zsym"] {
            assert!(is_served_face("Noto Sans Test", "Regular", &[script]), "{script}");
            assert!(!is_served_face("Noto Sans Test", "Bold", &[script]), "{script} Bold");
        }
        assert!(!is_served_face("BIZ UDPGothic", "Regular", &["Jpan", "Latn"]));
        assert!(!is_served_face("Noto Sans CJK SC", "Regular", &["Hans", "Latn"]));
        assert!(!is_served_face("Shippori Mincho", "Regular", &["Jpan", "Latn"]));
    }
}
