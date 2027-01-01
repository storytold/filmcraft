//! The page host mode's pure `saveAs` rule. It runs natively even though the rest of
//! the crate is wasm32-only.

#[path = "../../src/hostmode.rs"]
mod rules;

use rules::is_save_as;

#[test]
fn save_as_only_when_the_host_gains_a_new_document_file() {
    let movie = "/projects/Movie.fcproj";
    // Save of the document the host has, under its own name: it stays the document, so `false`.
    assert!(!is_save_as(movie, false, true, Some(movie)));
    // Save As, also under that name: a browser asks for none, so the host picks the new file.
    assert!(is_save_as(movie, true, true, Some(movie)));
    assert!(is_save_as("/projects/Trailer.fcproj", true, true, Some(movie)));
    // The first Save of a project the host never had: the file becomes the document's file.
    assert!(is_save_as("/projects/Opened.fcproj", false, true, None));
    assert!(is_save_as("/projects/Opened.fcproj", false, true, Some(movie)));
    // Save a Copy, exports, captions, the schema backup: copies; the document's file stays.
    assert!(!is_save_as("/projects/Movie copy.fcproj", false, false, Some(movie)));
    assert!(!is_save_as(movie, false, false, None));
    assert!(!is_save_as("/exports/captions.srt", false, false, None));
}
