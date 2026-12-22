//! The page host mode's pure `saveAs` rule. It runs natively even though the rest of
//! the crate is wasm32-only.

#[path = "../../src/hostmode.rs"]
mod rules;

use rules::is_save_as;

#[test]
fn save_as_only_when_the_host_gains_a_new_document_file() {
    // Save of the document the host opened, under its own name: it stays the document, so `false`.
    assert!(!is_save_as("/projects/Movie.fcproj", false, Some("/projects/Movie.fcproj"), Some("/projects/Movie.fcproj")));
    // Save As, also under that name: a browser asks for none, so the host picks the new file.
    assert!(is_save_as("/projects/Movie.fcproj", true, Some("/projects/Movie.fcproj"), Some("/projects/Movie.fcproj")));
    assert!(is_save_as("/projects/Trailer.fcproj", true, Some("/projects/Movie.fcproj"), Some("/projects/Trailer.fcproj")));
    // The first Save of a project the host never had: the file becomes the document's file.
    assert!(is_save_as("/projects/Opened.fcproj", false, None, Some("/projects/Opened.fcproj")));
    // Save a Copy, exports, captions, the schema backup: copies, in the frame of a Save As too;
    // the document's file stays.
    assert!(!is_save_as("/projects/Movie copy.fcproj", true, Some("/projects/Movie.fcproj"), Some("/projects/Movie.fcproj")));
    assert!(!is_save_as("/exports/trailer.mp4", false, Some("/projects/Movie.fcproj"), Some("/projects/Movie.fcproj")));
    assert!(!is_save_as("/exports/captions.srt", false, None, None));
}
