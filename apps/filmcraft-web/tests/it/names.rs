//! Browser files keep their own names in the virtual file table: picks, drops and Locate register
//! `File.name()` as it is. Runs natively.

#[path = "../../src/names.rs"]
mod rules;

use std::collections::HashSet;

use rules::virtual_path;

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// Register `names` in order into one table, as an import batch does.
fn register(names: &[&str]) -> Vec<String> {
    let mut table = HashSet::new();
    names
        .iter()
        .map(|n| {
            let p = virtual_path(n, |p| table.contains(p));
            table.insert(p.clone());
            p
        })
        .collect()
}

#[test]
fn picked_and_dropped_files_keep_their_names_and_frame_numbers() {
    let frames = ["shot_0001.png", "shot_0002.png", "shot_0010.png", "Interview Take 3.MOV"];
    let paths = register(&frames);
    for (name, path) in frames.iter().zip(&paths) {
        assert_eq!(file_name(path), *name, "{path}");
    }
    // the numbering that orders an image sequence survives
    let mut sorted = paths[..3].to_vec();
    sorted.sort();
    assert_eq!(sorted, paths[..3]);
}

#[test]
fn a_second_file_of_the_same_name_gets_a_numbered_name_beside_the_first() {
    let paths = register(&["clip.mov", "clip.mov", "clip.mov"]);
    assert_eq!(paths.iter().collect::<HashSet<_>>().len(), 3, "{paths:?}");
    assert_eq!(file_name(&paths[0]), "clip.mov");
    for p in &paths[1..] {
        let name = file_name(p);
        assert!(name.starts_with("clip (") && name.ends_with(").mov"), "{name}");
    }
}

#[test]
fn a_located_file_still_matches_the_missing_media_by_name() {
    // Link Media compares the stems of the missing file and the located one, ignoring case.
    let stem = |n: &str| n.rsplit_once('.').map_or(n, |(s, _)| s).to_ascii_lowercase();
    let missing = "/Volumes/Card/clip_0042.MP4";
    let located = register(&["unrelated.wav", "clip_0042.MP4"]);
    assert_eq!(stem(file_name(&located[1])), stem(file_name(missing)));
}

#[test]
fn media_kept_for_recovery_comes_back_at_the_same_path() {
    // `keep_media` stores `/files/<name>` as `media/<name>`; `restore_media` registers `<name>`.
    for name in ["clip.mov", "clip (2).mov", "shot_0003.png"] {
        let path = format!("/files/{name}");
        let kept = path.strip_prefix("/files/").unwrap_or_default();
        assert_eq!(virtual_path(kept, |_| false), path);
    }
}

#[test]
fn separators_in_a_name_never_make_a_subfolder() {
    let path = virtual_path("a/b\\c.wav", |_| false);
    assert_eq!(path.matches('/').count(), 2, "{path}");
    assert!(path.ends_with("c.wav"));
}
