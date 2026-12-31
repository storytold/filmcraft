//! Use a fresh process for the global document font database and host callback.
use filmcraft_text::fonts::{self, hosted};
use std::sync::{Arc, Mutex};

fn line(style: &str, file: &str, hash: &str) -> String {
    format!("Hosted Family | {style} | {file} | Arab,Latn | OFL-1.1 | licence.txt | {hash} | original work\n")
}

#[test]
fn hosted_fonts_list_before_loading_and_request_only_the_needed_file() {
    reject_invalid_manifests_before_installing();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let log = calls.clone();
    let digest = "aB".repeat(32);
    let generation = fonts::generation();
    let manifest = line("Bold", "fonts/bold.ttf", &digest) + &line("Regular", "fonts/text.ttc#2", &digest);
    hosted::install(&manifest, move |path, hash| log.lock().unwrap().push((path, hash))).unwrap();
    assert!(fonts::generation() > generation);
    assert_eq!(hosted::families(), ["Hosted Family"]);
    let (_, styles) = fonts::families().into_iter().find(|(family, _)| family == "Hosted Family").unwrap();
    assert_eq!(styles, ["Regular", "Bold"]);
    fonts::resolve("Inter", "Regular");
    assert!(calls.lock().unwrap().is_empty());
    assert!(fonts::resolve("hosted family", "Bold").missing);
    assert_eq!(*calls.lock().unwrap(), [("fonts/bold.ttf", [0xab; 32])]);
    let mut face = filmcraft_text::sfnt::read_faces_bytes(fonts::INTER_REGULAR).remove(0);
    face.family = "Hosted Family".into();
    assert!(!hosted::listed("fonts/text.ttc", &face));
    face.index = 2;
    assert!(hosted::listed("fonts/text.ttc", &face));
    let inter = fonts::resolve("Inter", "Regular").face;
    // A build with an embedded Arabic face can already cover Persian.
    if fonts::fallback_for('پ', inter) == inter {
        assert_eq!(calls.lock().unwrap().last(), Some(&("fonts/text.ttc", [0xab; 32])));
    }
}

fn reject_invalid_manifests_before_installing() {
    let digest = "ab".repeat(32);
    for file in ["../f.ttf", "fonts/../f.ttf", "fonts/%2e%2e/f.otf", "fonts/\\bad.ttf", "https://example.org/f.ttf", "fonts/unrelated.html"] {
        assert!(hosted::install(&line("Regular", file, &digest), |_, _| panic!()).is_err(), "{file}");
    }
    for hash in ["", "abc", &"gg".repeat(32)] {
        assert!(hosted::install(&line("Regular", "fonts/f.ttf", hash), |_, _| panic!()).is_err());
    }
}
