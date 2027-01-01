//! The pure host message rules. It runs natively even though the rest of
//! the crate is wasm32-only.

#[path = "../../src/hostmode.rs"]
mod rules;

use rules::is_save_as;

#[test]
fn a_host_gets_missing_originals_by_id_without_private_paths() {
    let (files, incomplete) = rules::media_request([
        (9, "/private/local/take.wav", false),
        (12, r"C:\session\take.wav", false),
        (17, "/files/intentional.wav", true),
        (u64::MAX, "single.wav", false),
    ]);
    assert_eq!(files, [(9, "take.wav"), (12, "take.wav"), (u64::MAX, "single.wav")]);
    assert!(!incomplete);
    assert_eq!(rules::media_request([(13, "voice.wav", true)]), (vec![], false));
}

#[test]
fn a_host_request_is_bounded_and_reports_omissions() {
    let long = "x".repeat(256);
    let (files, incomplete) = rules::media_request([(1, "a/..", false), (2, "b/\n.wav", false), (3, "c/", false), (4, long.as_str(), false)]);
    assert!(files.is_empty() && incomplete);
    let (files, incomplete) = rules::media_request((0..).map(|id| (id, "clip.wav", false)));
    assert_eq!(files.len(), rules::MAX_REQUEST_FILES);
    assert!(incomplete);
}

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
