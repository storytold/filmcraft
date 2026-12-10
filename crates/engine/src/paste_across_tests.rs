//! Clips copied in one project paste into another (`paste_across`): the items they use come along.

use std::collections::BTreeSet;

use filmcraft_project::{ItemId, ItemKind, MediaRef, ParamValue, Project, TrackItem};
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
    s.execute("file.newProject", json!({"name": "Other", "force": true})).unwrap();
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

fn unique_temp_dir(tag: &str) -> std::path::PathBuf {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("fc-paste-{tag}-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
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
    // pasting again reuses the brought-in items without adding duplicates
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
fn paste_undo_and_paste_again_keeps_media_even_when_ids_are_reused() {
    let mut s = demo();
    copy_all(&mut s);
    let source = s.project.clone();
    let copied: Vec<(String, Option<MediaRef>)> = s.state.clipboard.iter().map(|c| (c.2.name.clone(), media(&source, c.2.item))).collect();
    assert!(!copied.is_empty());

    new_project(&mut s);
    s.execute("edit.paste", json!({})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    assert!(clips(&s).is_empty());

    // Paste immediately after undo: items must come back instead of dangling.
    s.execute("edit.paste", json!({})).unwrap();
    for c in clips(&s) {
        let want = copied.iter().find(|(n, _)| *n == c.name).expect("a copied clip");
        assert_eq!(media(&s.project, c.item), want.1, "after undo+paste, {} still plays its original media", c.name);
    }
    no_dangling_items(&s.project);

    // Undo again and allocate new items that reuse the undone IDs.
    s.execute("edit.undo", json!({})).unwrap();
    for i in 0..8 {
        s.execute("file.newColorMatte", json!({"color": format!("#{i:02x}3366"), "seconds": 5.0})).unwrap();
    }
    s.execute("edit.paste", json!({})).unwrap();
    let pasted = clips(&s);
    assert_eq!(pasted.len(), copied.len());
    for c in &pasted {
        let want = copied.iter().find(|(n, _)| *n == c.name).expect("a copied clip");
        assert_eq!(media(&s.project, c.item), want.1, "after undo+mattes+paste, {} must not turn into a color matte", c.name);
    }
    no_dangling_items(&s.project);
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
fn nested_sequence_reassigns_internal_ids_without_colliding() {
    let mut s = demo();
    s.execute("edit.selectAll", json!({})).unwrap();
    s.execute("clip.nest", json!({"name": "Nest"})).unwrap();
    copy_all(&mut s);

    // Paste into a fresh copy of the demo project whose sequences have the exact same original IDs.
    s.execute("file.openDemoProject", json!({"force": true})).unwrap();
    s.execute("file.newSequence", json!({"name": "Target"})).unwrap();
    s.execute("edit.paste", json!({})).unwrap();

    let mut seen_tracks = BTreeSet::new();
    let mut seen_clips = BTreeSet::new();
    let mut seen_markers = BTreeSet::new();
    for seq in s.project.items.values().filter_map(|i| i.as_sequence()) {
        for m in &seq.markers {
            assert!(seen_markers.insert(m.id), "duplicate sequence marker id {:?}", m.id);
        }
        for t in seq.all_tracks().chain(&seq.submix_tracks) {
            assert!(seen_tracks.insert(t.id), "duplicate track id {:?}", t.id);
            for c in &t.items {
                assert!(seen_clips.insert(c.id), "duplicate clip id {:?}", c.id);
                for m in &c.markers {
                    assert!(seen_markers.insert(m.id), "duplicate clip marker id {:?}", m.id);
                }
            }
        }
    }
    no_dangling_items(&s.project);
}

#[test]
fn a_project_lut_a_pasted_clip_uses_comes_along() {
    let dir = unique_temp_dir("lut");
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
    let lumetri = pasted.effect("lumetri").expect("lumetri effect");
    let ParamValue::Text(look_ref) = &lumetri.param("look_lut").unwrap().value else { panic!("expected text look_lut") };
    let id = look_ref.strip_prefix("lib:").expect("a project LUT reference");
    let lut = s.project.luts.iter().find(|l| l.id == id).unwrap_or_else(|| panic!("lib:{id} is in this project"));
    assert_eq!(lut.text, text);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn paste_attributes_across_projects_brings_lumetri_look() {
    let dir = unique_temp_dir("paste-attrs-lut");
    let cube = dir.join("look.cube");
    std::fs::write(&cube, "LUT_3D_SIZE 2\n0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n").unwrap();
    let mut s = demo();
    let src_clip = s.active_sequence().unwrap().video_tracks[0].items[0].id;
    s.execute("lumetri.setLook", json!({"clip": src_clip.0, "path": cube.to_string_lossy()})).unwrap();
    let text = s.project.luts.first().expect("look in source LUT library").text.clone();
    s.execute("timeline.select", json!({"clips": [src_clip.0], "linked": false})).unwrap();
    s.execute("edit.copy", json!({})).unwrap();

    // Open another project with a target clip and Paste Attributes.
    s.execute("file.openDemoProject", json!({"force": true})).unwrap();
    assert!(s.project.luts.is_empty());
    let dst_clip = s.active_sequence().unwrap().video_tracks[0].items[0].id;
    s.execute("timeline.select", json!({"clips": [dst_clip.0], "linked": false})).unwrap();
    s.execute("edit.pasteAttributes", json!({})).unwrap();

    let check_look = |s: &Session| {
        let (_, target) = s.active_sequence().unwrap().find_item(dst_clip).unwrap();
        let lumetri = target.effect("lumetri").expect("lumetri pasted");
        let ParamValue::Text(look_ref) = &lumetri.param("look_lut").unwrap().value else { panic!("expected text look_lut") };
        let id = look_ref.strip_prefix("lib:").expect("lib: ref");
        let lut = s.project.luts.iter().find(|l| l.id == id).expect("LUT imported into destination");
        assert_eq!(lut.text, text);
    };
    check_look(&s);

    // One undo removes both the pasted effect and the imported LUT; pasting again brings it back.
    s.execute("edit.undo", json!({})).unwrap();
    assert!(s.project.luts.is_empty(), "undo removes the imported LUT");
    assert!(s.active_sequence().unwrap().find_item(dst_clip).unwrap().1.effect("lumetri").is_none());
    s.execute("edit.pasteAttributes", json!({})).unwrap();
    check_look(&s);

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn generators_with_different_durations_are_not_reused() {
    let mut s = Session::default();
    s.execute("file.newProject", json!({"name": "Src"})).unwrap();
    s.execute("file.newSequence", json!({"name": "Seq"})).unwrap();
    let long_bars = s.execute("file.newBarsAndTone", json!({"seconds": 10.0})).unwrap()["item"].as_u64().unwrap();
    let long_dur = s.project.item(ItemId(long_bars)).unwrap().as_media().unwrap().info.duration;
    s.execute("timeline.place", json!({"item": long_bars})).unwrap();
    copy_all(&mut s);

    // Destination has a 1-second BarsAndTone; pasting the 10-second clip must not reuse it.
    s.execute("file.newProject", json!({"name": "Dst", "force": true})).unwrap();
    s.execute("file.newSequence", json!({"name": "Target"})).unwrap();
    let short_bars = s.execute("file.newBarsAndTone", json!({"seconds": 1.0})).unwrap()["item"].as_u64().unwrap();
    let short_dur = s.project.item(ItemId(short_bars)).unwrap().as_media().unwrap().info.duration;
    assert_ne!(long_dur, short_dur);

    s.execute("edit.paste", json!({})).unwrap();
    let pasted = clips(&s);
    assert!(!pasted.is_empty());
    for c in &pasted {
        assert_ne!(c.item, ItemId(short_bars), "must not reuse shorter BarsAndTone");
        assert_eq!(s.project.item(c.item).unwrap().as_media().unwrap().info.duration, long_dur);
    }
    no_dangling_items(&s.project);
}

#[test]
fn literal_text_matching_lut_id_is_not_rewritten() {
    let dir = unique_temp_dir("lut-literal");
    let cube_a = dir.join("a.cube");
    let cube_b = dir.join("b.cube");
    std::fs::write(&cube_a, "LUT_3D_SIZE 2\n0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n").unwrap();
    std::fs::write(&cube_b, "LUT_3D_SIZE 2\n1 0 0\n0 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n").unwrap();

    let mut s = demo();
    let clip_id = s.active_sequence().unwrap().video_tracks[0].items[0].id;
    s.execute("lumetri.setLook", json!({"clip": clip_id.0, "path": cube_a.to_string_lossy()})).unwrap();
    let orig_ref = format!("lib:{}", s.project.luts[0].id);

    // Put the exact `lib:<id>` string into clip name, marker name, and a graphic text layer.
    s.edit("Set literal text", |p, st| {
        let marker_id = filmcraft_project::MarkerId(p.alloc_id());
        let seq = p.sequence_mut(st.active_sequence.unwrap()).unwrap();
        let (_, c) = seq.find_item_mut(clip_id).unwrap();
        c.name = orig_ref.clone();
        c.markers.push(filmcraft_project::Marker {
            id: marker_id,
            start: filmcraft_time::Tick::ZERO,
            duration: filmcraft_time::Tick::ZERO,
            name: orig_ref.clone(),
            comment: orig_ref.clone(),
            color: filmcraft_project::Label::Green,
            kind: Default::default(),
            url: String::new(),
            author: String::new(),
            custom_color: None,
        });
        c.effects.push(filmcraft_project::graphic::new_text_layer(&orig_ref, filmcraft_geom::Vec2::new(0.0, 0.0), 48.0));
        Ok(())
    })
    .unwrap();
    s.execute("timeline.select", json!({"clips": [clip_id.0], "linked": false})).unwrap();
    s.execute("edit.copy", json!({})).unwrap();

    // Destination already has a different LUT occupying the same or earlier ID space so the imported LUT gets a new ID.
    new_project(&mut s);
    s.execute("lut.import", json!({"path": cube_b.to_string_lossy()})).unwrap();
    // Advance next_id so the newly allocated LUT id definitely differs from orig_ref.
    s.edit("Bump next_id", |p, _| {
        p.next_id += 500;
        Ok(())
    })
    .unwrap();
    s.execute("edit.paste", json!({})).unwrap();

    let pasted = clips(&s).into_iter().find(|c| c.effect("lumetri").is_some()).unwrap();
    let ParamValue::Text(new_look) = &pasted.effect("lumetri").unwrap().param("look_lut").unwrap().value else { panic!() };
    assert_ne!(new_look, &orig_ref, "LUT parameter should have been remapped to destination id");
    assert_eq!(pasted.name, orig_ref, "clip name must not be rewritten");
    assert_eq!(pasted.markers[0].name, orig_ref, "marker name must not be rewritten");
    let text_layer = pasted.graphic_layers().next().expect("graphic text layer");
    assert_eq!(text_layer.param("text").unwrap().value, ParamValue::Text(orig_ref), "graphic literal text must not be rewritten");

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
    let doc = std::env::temp_dir().join("projects").join("show").join("edit.filmcraft");
    let resolve_src = |p: &str| crate::doc_path::resolve(p, Some(&doc)).ok();
    let res = crate::paste_across::bring_in(&mut dst, &src, &mut clips, &resolve_src, &|p: &str| Some(p.to_string()), None).unwrap();
    assert_eq!(res.added.iter().map(|(_, new)| *new).collect::<Vec<_>>(), vec![clips[0].2.item]);
    let m = dst.item(clips[0].2.item).and_then(|i| i.as_media()).unwrap();
    let expected_media = crate::doc_path::resolve("media/a.mov", Some(&doc)).unwrap();
    let expected_proxy = crate::doc_path::resolve("proxies/a.mov", Some(&doc)).unwrap();
    assert_eq!(m.media, MediaRef::File { path: expected_media });
    assert_eq!(m.proxy, Some(MediaRef::File { path: expected_proxy }));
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
    let res = crate::paste_across::bring_in(&mut dst, &src, &mut clips, &|p: &str| Some(p.to_string()), &|p: &str| Some(p.to_string()), None).unwrap();
    assert_eq!(res.added.len(), 2);
    let Some(ItemKind::Subclip { parent, .. }) = dst.item(clips[0].2.item).map(|i| &i.kind) else { panic!("a subclip") };
    assert!(dst.item(*parent).is_some());
}

/// A media path the source project refuses to follow (stored relative, never saved) is not opened as given once
/// pasted: it stays a stored path, under the same guard, even across successive saved projects.
#[test]
fn a_refused_media_path_keeps_its_guard() {
    let mut s = demo();
    let clip = s.active_sequence().unwrap().video_tracks[0].items[0].clone();
    let mut p = (*s.project).clone();
    p.item_mut(clip.item).and_then(|i| i.as_media_mut()).expect("demo footage").media = MediaRef::File { path: "relative/a.mov".into() };
    s.project = std::sync::Arc::new(p);
    s.media.add_stored(&s.project, None);
    assert!(s.media.follow("relative/a.mov").is_err());

    s.execute("timeline.select", json!({"clips": [clip.id.0], "linked": false})).unwrap();
    s.execute("edit.copy", json!({})).unwrap();

    // Failed paste on a locked track must not add the refused guard to the destination pool.
    new_project(&mut s);
    let seq_id = s.state.active_sequence.unwrap();
    s.edit("Lock V1", |p, _| {
        p.sequence_mut(seq_id).unwrap().video_tracks[0].locked = true;
        Ok(())
    })
    .unwrap();
    assert!(s.execute("edit.paste", json!({})).is_err());
    assert!(!s.media.has_stored_path("relative/a.mov"), "failed paste must not mutate destination path guards");

    // Unlock and paste into a saved project B: guard is recorded with the original None document context.
    s.edit("Unlock V1", |p, _| {
        p.sequence_mut(seq_id).unwrap().video_tracks[0].locked = false;
        Ok(())
    })
    .unwrap();
    let doc_b = std::env::temp_dir().join("saved-b.fcproj");
    s.path = Some(doc_b.to_string_lossy().into_owned());
    s.execute("edit.paste", json!({})).unwrap();
    assert!(s.media.follow("relative/a.mov").is_err(), "an unsaved project's relative path is not followed");

    // Copy from saved project B and paste into project C: still refused (must not re-resolve against B).
    copy_all(&mut s);
    new_project(&mut s);
    s.execute("edit.paste", json!({})).unwrap();
    assert!(s.media.follow("relative/a.mov").is_err(), "refusal provenance survives copy from saved project B");
}

#[test]
fn explicit_relative_import_is_not_rewritten_to_source_document_folder() {
    let mut s = demo();
    let clip = s.active_sequence().unwrap().video_tracks[0].items[0].clone();
    let mut p = (*s.project).clone();
    p.item_mut(clip.item).and_then(|i| i.as_media_mut()).expect("demo footage").media = MediaRef::File { path: "media/explicit.mov".into() };
    s.project = std::sync::Arc::new(p);
    // Explicitly imported path: allowed (not in MediaPool::stored), even though the source project has a saved path.
    s.media.allow("media/explicit.mov");
    let doc_a = std::env::temp_dir().join("elsewhere").join("a.fcproj");
    s.path = Some(doc_a.to_string_lossy().into_owned());

    s.execute("timeline.select", json!({"clips": [clip.id.0], "linked": false})).unwrap();
    s.execute("edit.copy", json!({})).unwrap();

    new_project(&mut s);
    s.execute("edit.paste", json!({})).unwrap();
    let pasted = clips(&s);
    assert_eq!(media(&s.project, pasted[0].item), Some(MediaRef::File { path: "media/explicit.mov".into() }));
    assert_eq!(s.media.follow("media/explicit.mov").ok().as_deref(), Some("media/explicit.mov"));
}

#[test]
fn rejects_exhausted_id_space_without_exceeding_max_next_id() {
    let s = demo();
    let mut src = (*s.project).clone();
    src.next_id = Project::MAX_NEXT_ID;
    let clip = s.active_sequence().unwrap().video_tracks[0].items[0].clone();

    // A normal destination must NOT inherit src.next_id == MAX_NEXT_ID.
    let mut normal_dst = Project::new("Normal");
    let mut c1 = vec![(filmcraft_project::TrackKind::Video, 0, clip.clone())];
    crate::paste_across::bring_in(&mut normal_dst, &src, &mut c1, &|p: &str| Some(p.to_string()), &|p: &str| Some(p.to_string()), None).unwrap();
    assert!(normal_dst.next_id < Project::MAX_NEXT_ID, "normal destination stays far below MAX_NEXT_ID");

    // A destination already at MAX_NEXT_ID must reject importing a new item rather than exceeding MAX_NEXT_ID.
    let mut full_dst = Project::new("Full");
    full_dst.next_id = Project::MAX_NEXT_ID;
    let mut c2 = vec![(filmcraft_project::TrackKind::Video, 0, clip)];
    assert!(
        crate::paste_across::bring_in(&mut full_dst, &src, &mut c2, &|p: &str| Some(p.to_string()), &|p: &str| Some(p.to_string()), None).is_err(),
        "must reject when destination ID space is exhausted"
    );
    assert!(full_dst.next_id <= Project::MAX_NEXT_ID);
}
