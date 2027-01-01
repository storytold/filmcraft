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
    use hosted::Status;
    hosted::manifest_pending(true);
    assert_eq!(hosted::for_export(|| ()).1, Status::Loading);
    hosted::manifest_pending(false);
    let manifest = line("Bold", "fonts/bold.ttf", &digest)
        + &line("Regular", "fonts/text.ttc#2", &digest)
        + &line("Italic", "fonts/text.ttc#1", &digest).replace("Arab,Latn", "Latn")
        + &line("Regular", "fonts/next.ttf", &digest).replace("Hosted Family", "Next Family");
    hosted::install(&manifest, move |path, hash| log.lock().unwrap().push((path, hash))).unwrap();
    assert!(fonts::generation() > generation);
    assert_eq!(hosted::families(), ["Hosted Family", "Next Family"]);
    assert_eq!(hosted::styles("Hosted Family").collect::<Vec<_>>(), ["Bold", "Regular", "Italic"]);
    let (_, styles) = fonts::families().into_iter().find(|(family, _)| family == "Hosted Family").unwrap();
    assert_eq!(styles, ["Regular", "Bold", "Italic"]);
    fonts::resolve("Inter", "Regular");
    assert!(calls.lock().unwrap().is_empty());
    let resolve = || fonts::resolve("hosted family", "Bold");
    assert!(resolve().missing);
    assert_eq!(hosted::for_export(resolve).1, Status::Loading);
    assert_eq!(hosted::for_export(|| fonts::resolve("Inter", "Regular")).1, Status::Ready);
    hosted::finish("fonts/bold.ttf", &[]);
    assert_eq!(hosted::for_export(resolve).1, Status::Fallback);
    // A failed file must not defeat the layout cache for unrelated text.
    let cached = || filmcraft_text::layout("ok", &filmcraft_text::TextStyle::default(), &Default::default());
    let preview = cached();
    let (exported, status) = hosted::for_export(cached);
    assert_eq!(status, Status::Ready);
    assert!(Arc::ptr_eq(&preview, &exported), "an unaffected layout was rebuilt");
    let failed = || {
        filmcraft_text::layout(
            "X",
            &filmcraft_text::TextStyle { family: "Hosted Family".into(), style: "Bold".into(), ..Default::default() },
            &Default::default(),
        )
    };
    let preview = failed();
    let (exported, status) = hosted::for_export(failed);
    assert_eq!(status, Status::Fallback, "cached fallback must still warn");
    assert!(Arc::ptr_eq(&preview, &exported));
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
        let draw = || fonts::fallback_for('پ', inter);
        let before = fonts::generation();
        // This collection contains only the italic face. The missing
        // regular face must not block the next Arabic candidate.
        face.index = 1;
        face.style = "Italic".into();
        hosted::finish("fonts/text.ttc", &[face]);
        assert_eq!(hosted::for_export(|| fonts::resolve("Hosted Family", "Italic")).1, Status::Ready);
        assert_eq!(hosted::for_export(|| fonts::resolve("Hosted Family", "Regular")).1, Status::Fallback);
        assert!(fonts::generation() > before);
        assert_eq!(hosted::for_export(draw).1, Status::Loading);
        assert_eq!(calls.lock().unwrap().last(), Some(&("fonts/next.ttf", [0xab; 32])));
        hosted::finish("fonts/next.ttf", &[]);
        assert_eq!(hosted::for_export(draw).1, Status::Fallback);
        assert_eq!(calls.lock().unwrap().len(), 3);
    }
}

fn reject_invalid_manifests_before_installing() {
    let digest = "ab".repeat(32);
    for (one, two) in [("fonts/latin.ttf", "fonts/arabic.ttf"), ("fonts/f.ttc#0", "fonts/f.ttc#1")] {
        let repeat = line("Regular", one, &digest) + &line("regular", two, &digest).replace("Hosted Family", "hosted family").replace("Arab,Latn", "Arab");
        let err = hosted::install(&repeat, |_, _| panic!()).unwrap_err();
        assert!(err.contains("duplicate font face"), "{err}");
    }
    for file in ["../f.ttf", "fonts/../f.ttf", "fonts/%2e%2e/f.otf", "fonts/\\bad.ttf", "https://example.org/f.ttf", "fonts/unrelated.html"] {
        assert!(hosted::install(&line("Regular", file, &digest), |_, _| panic!()).is_err(), "{file}");
    }
    for hash in ["", "abc", &"gg".repeat(32)] {
        assert!(hosted::install(&line("Regular", "fonts/f.ttf", hash), |_, _| panic!()).is_err());
    }
}
