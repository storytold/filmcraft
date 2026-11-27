//! The page host mode's pure rules (open names, project or media). They run
//! natively even though the rest of the crate is wasm32-only.

#[path = "../../src/hostmode.rs"]
mod rules;

use rules::is_save_as;

#[test]
fn save_as_only_when_the_host_gains_a_new_document_file() {
    // Save of the document the host opened, under its own name — and a Save As back to the
    // file the host already has as the document: it stays the document, so `false`.
    assert!(!is_save_as("/projects/Movie.fcproj", Some("/projects/Movie.fcproj"), Some("/projects/Movie.fcproj")));
    // Save As (the session adopts the written path), and the first Save of an untitled
    // project: the file becomes the document's file, new to the host.
    assert!(is_save_as("/projects/Trailer.fcproj", Some("/projects/Movie.fcproj"), Some("/projects/Trailer.fcproj")));
    assert!(is_save_as("/projects/Untitled.fcproj", None, Some("/projects/Untitled.fcproj")));
    // Save a Copy, exports, captions, the schema backup: copies; the document's file stays.
    assert!(!is_save_as("/projects/Movie copy.fcproj", Some("/projects/Movie.fcproj"), Some("/projects/Movie.fcproj")));
    assert!(!is_save_as("/exports/trailer.mp4", Some("/projects/Movie.fcproj"), Some("/projects/Movie.fcproj")));
    assert!(!is_save_as("/exports/captions.srt", None, None));
}

