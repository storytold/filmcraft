//! Clips copied in one project paste into another (`paste_across`): the items they use come along.

use filmcraft_project::{ItemId, ItemKind, MediaRef, Project, TrackItem};
use serde_json::json;

use crate::Session;

fn demo() -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s
}

fn clips(s: &Session) -> Vec<TrackItem> {
    s.active_sequence().unwrap().all_tracks().flat_map(|t| t.items.clone()).collect()
}

fn copy_all(s: &mut Session) {
    s.execute("edit.selectAll", json!({})).unwrap();
    s.execute("edit.copy", json!({})).unwrap();
}

fn new_project(s: &mut Session) {
    s.execute("file.newProject", json!({"name": "Other"})).unwrap();
    s.execute("file.newSequence", json!({"name": "Target"})).unwrap();
}

/// Every item a clip of any sequence names is in the project (nested sequences included).
fn no_dangling_items(p: &Project) {
    for q in p.items.values().filter_map(|i| i.as_sequence()) {
        for c in q.all_tracks().flat_map(|t| &t.items) {
            assert!(p.item(c.item).is_some(), "{} names item {:?}, which is not in the project", c.name, c.item);
        }
    }
}

fn media(p: &Project, id: ItemId) -> Option<MediaRef> {
    p.item(id).and_then(|i| i.as_media()).map(|m| m.media.clone())
}

#[test]
fn clips_copied_in_one_project_paste_into_another() {
    let mut s = demo();
    copy_all(&mut s);
    let source = s.project.clone();
    let copied: Vec<(String, Option<MediaRef>)> = s.state.clipboard.iter().map(|c| (c.2.name.clone(), media(&source, c.2.item))).collect();
    assert!(!copied.is_empty());
    new_project(&mut s);
    assert_eq!(s.state.clipboard.len(), copied.len(), "opening another project keeps the clipboard");
    let before = s.project.items.len();
    s.execute("edit.paste", json!({})).unwrap();
    let pasted = clips(&s);
    assert_eq!(pasted.len(), copied.len());
    for c in &pasted {
        let want = copied.iter().find(|(n, _)| *n == c.name).expect("a copied clip");
        assert!(s.project.item(c.item).is_some(), "{} has its item in this project", c.name);
        assert_eq!(media(&s.project, c.item), want.1, "{} plays the same media", c.name);
    }
    no_dangling_items(&s.project);
    let after = s.project.items.len();
    assert!(after > before, "the media came along");
    // the clipboard now holds this project's clips: pasting again brings nothing more in
    s.execute("edit.paste", json!({})).unwrap();
    assert_eq!(s.project.items.len(), after);
    assert_eq!(clips(&s).len(), 2 * copied.len());
    // one undo step per paste, the brought-in items with the first
    s.execute("edit.undo", json!({})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    assert!(clips(&s).is_empty());
    assert_eq!(s.project.items.len(), before);
}

#[test]
fn media_the_target_already_has_is_reused() {
    let mut s = demo();
    copy_all(&mut s);
    let n = s.state.clipboard.len();
    // another copy of the same media (the demo's footage), in a different project
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.execute("file.newSequence", json!({"name": "Target"})).unwrap();
    let before = s.project.items.len();
    s.execute("edit.paste", json!({})).unwrap();
    assert_eq!(clips(&s).len(), n);
    assert_eq!(s.project.items.len(), before, "no second copy of media the project has");
    no_dangling_items(&s.project);
}

#[test]
fn a_nested_sequence_brings_what_it_contains() {
    let mut s = demo();
    s.execute("edit.selectAll", json!({})).unwrap();
    s.execute("clip.nest", json!({"name": "Nest"})).unwrap();
    copy_all(&mut s);
    new_project(&mut s);
    s.execute("edit.paste", json!({})).unwrap();
    let pasted = clips(&s);
    let nest = pasted.iter().find_map(|c| s.project.item(c.item).filter(|i| i.name == "Nest")).expect("the nested sequence came along");
    let inner = nest.as_sequence().expect("a sequence");
    assert!(inner.all_tracks().any(|t| !t.items.is_empty()), "with its clips");
    no_dangling_items(&s.project);
}

#[test]
fn a_project_lut_a_pasted_clip_uses_comes_along() {
    let dir = std::env::temp_dir().join(format!("fc-paste-lut-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let cube = dir.join("look.cube");
    std::fs::write(&cube, "LUT_3D_SIZE 2\n0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n").unwrap();
    let mut s = demo();
    let clip = s.active_sequence().unwrap().video_tracks[0].items[0].id;
    s.execute("lumetri.setLook", json!({"clip": clip.0, "path": cube.to_string_lossy()})).unwrap();
    let text = s.project.luts.first().expect("the look is in the LUT library").text.clone();
    s.execute("timeline.select", json!({"clips": [clip.0], "linked": false})).unwrap();
    s.execute("edit.copy", json!({})).unwrap();
    new_project(&mut s);
    s.execute("edit.paste", json!({})).unwrap();
    let pasted = clips(&s).into_iter().find(|c| c.effects.iter().any(|e| e.effect == "lumetri")).expect("the graded clip");
    let refs: Vec<String> = serde_json::to_value(&pasted).unwrap().to_string().split('"').filter_map(|w| w.strip_prefix("lib:").map(str::to_string)).collect();
    assert!(!refs.is_empty(), "the clip names a project LUT");
    for id in refs {
        let lut = s.project.luts.iter().find(|l| l.id == id).unwrap_or_else(|| panic!("lib:{id} is in this project"));
        assert_eq!(lut.text, text);
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn relative_media_paths_are_stored_as_the_files_they_open() {
    let s = demo();
    let mut src = (*s.project).clone();
    let clip = s.active_sequence().unwrap().video_tracks[0].items[0].clone();
    let item = src.item_mut(clip.item).and_then(|i| i.as_media_mut()).expect("demo footage");
    item.media = MediaRef::File { path: "media/a.mov".into() };
    item.proxy = Some(MediaRef::File { path: "proxies/a.mov".into() });
    let mut clips = vec![(filmcraft_project::TrackKind::Video, 0, clip)];
    let mut dst = Project::new("Other");
    let doc = "/projects/show/edit.filmcraft";
    let resolve_src = |p: &str| crate::doc_path::resolve(p, Some(std::path::Path::new(doc))).unwrap_or_else(|_| p.to_string());
    let added = crate::paste_across::bring_in(&mut dst, &src, &mut clips, &resolve_src, &|p: &str| p.to_string());
    assert_eq!(added, vec![clips[0].2.item]);
    let m = dst.item(clips[0].2.item).and_then(|i| i.as_media()).unwrap();
    assert_eq!(m.media, MediaRef::File { path: "/projects/show/media/a.mov".into() });
    assert_eq!(m.proxy, Some(MediaRef::File { path: "/projects/show/proxies/a.mov".into() }));
    assert!(dst.next_id >= src.next_id, "ids copied inside items stay clear of the ones handed out next");
}

/// A damaged source whose subclips name each other (or a nest inside itself) still pastes: the walk is bounded.
#[test]
fn cyclic_references_in_the_source_do_not_hang() {
    let s = demo();
    let mut src = (*s.project).clone();
    let clip = s.active_sequence().unwrap().video_tracks[0].items[0].clone();
    let a = ItemId(src.alloc_id());
    let b = ItemId(src.alloc_id());
    let range = filmcraft_time::TimeRange::new(filmcraft_time::Tick::ZERO, filmcraft_time::Tick(1000));
    for (id, parent) in [(a, b), (b, a)] {
        let it =
            filmcraft_project::ProjectItem { id, kind: ItemKind::Subclip { parent, range, restrict_trims: false }, ..src.item(clip.item).unwrap().clone() };
        src.items.insert(id, it);
    }
    let mut clips = vec![(filmcraft_project::TrackKind::Video, 0, TrackItem { item: a, ..clip })];
    let mut dst = Project::new("Other");
    let added = crate::paste_across::bring_in(&mut dst, &src, &mut clips, &|p: &str| p.to_string(), &|p: &str| p.to_string());
    assert_eq!(added.len(), 2);
    let Some(ItemKind::Subclip { parent, .. }) = dst.item(clips[0].2.item).map(|i| &i.kind) else { panic!("a subclip") };
    assert!(dst.item(*parent).is_some());
}

/// A media path the source project refuses to follow (stored relative, never saved) is not opened as given once
/// pasted: it stays a stored path, under the same guard.
#[test]
fn a_refused_media_path_keeps_its_guard() {
    let mut s = demo();
    let clip = s.active_sequence().unwrap().video_tracks[0].items[0].clone();
    let mut p = (*s.project).clone();
    p.item_mut(clip.item).and_then(|i| i.as_media_mut()).expect("demo footage").media = MediaRef::File { path: "relative/a.mov".into() };
    s.project = std::sync::Arc::new(p);
    s.execute("timeline.select", json!({"clips": [clip.id.0], "linked": false})).unwrap();
    s.execute("edit.copy", json!({})).unwrap();
    new_project(&mut s);
    s.execute("edit.paste", json!({})).unwrap();
    assert!(s.media.follow("relative/a.mov").is_err(), "an unsaved project's relative path is not followed");
}
