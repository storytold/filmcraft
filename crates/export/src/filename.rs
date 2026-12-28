//! Output file names: what an export refuses, and the names made from a project's own texts (#1158).
//! Native directory separators and drive prefixes belong to the path, not to its file name.

use std::path::Path;

const INVALID_CHARACTERS: &str = "File name cannot contain < > : \" / \\ | ? * or control characters.";
const MISSING_FILENAME: &str = "Choose an output file name.";

fn forbidden(c: char) -> bool {
    c.is_control() || r#"<>:"/\|?*"#.contains(c)
}

/// Refuse the characters that not every system can keep in a file name.
pub fn validate_output_filename(name: &str) -> Result<(), &'static str> {
    if name.contains(forbidden) { Err(INVALID_CHARACTERS) } else { Ok(()) }
}

/// Validate only the file name of a native output path.
pub fn validate_output_path(path: &str) -> Result<(), &'static str> {
    let name = Path::new(path).file_name().and_then(|n| n.to_str()).ok_or(MISSING_FILENAME)?;
    validate_output_filename(name)
}

/// Convert project-derived display text into exactly one safe output filename component. Only what
/// [`validate_output_filename`] refuses is replaced, so other punctuation, Unicode and combining
/// marks keep their spelling.
pub fn file_safe(name: &str) -> String {
    let name = name.replace(forbidden, "_");
    let name = name.trim();
    if name.is_empty() || matches!(name, "." | "..") { "Export".into() } else { name.into() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forbidden_filename_characters_are_rejected_without_renaming() {
        for c in ['<', '>', ':', '"', '/', '\\', '|', '?', '*', '\0', '\u{1f}', '\u{7f}'] {
            assert!(validate_output_filename(&format!("movie{c}draft.mp4")).is_err(), "{c:?}");
        }
        for name in ["movie draft.mp4", "映像 café 🎬.mp4", "frame_%04d.png", ".hidden.mp4"] {
            assert!(validate_output_filename(name).is_ok(), "{name}");
        }
    }

    #[test]
    fn native_paths_keep_directory_separators_and_image_sequence_placeholders() {
        let relative = Path::new("exports").join("映像 final 100%.mp4");
        assert!(validate_output_path(relative.to_str().unwrap()).is_ok());
        assert!(validate_output_path("exports/frame_%04d.png").is_ok());
        for path in ["", ".", ".."] {
            assert!(validate_output_path(path).is_err());
        }
        assert!(validate_output_path("exports/movie?draft.mp4").is_err());
        #[cfg(windows)]
        for path in [r"C:\Movies\映像 final.mp4", r"\\server\share\frame_%04d.png", r"\\?\C:\Movies\movie.mp4"] {
            assert!(validate_output_path(path).is_ok(), "{path}");
        }
        #[cfg(not(windows))]
        {
            assert!(validate_output_path("/exports/folder:allowed/映像 final.mp4").is_ok());
            assert!(validate_output_path(r"exports/movie\draft.mp4").is_err());
        }
    }
}
