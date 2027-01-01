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

#[test]
fn same_file_with_different_proxy_interpret_transcript_or_narration_is_not_reused() {
    let s = demo();
    let base_clip = s.active_sequence().unwrap().video_tracks[0].items[0].clone();
    let src_base = (*s.project).clone();
    let src_item_id = base_clip.item;

    let doc = std::env::temp_dir().join("projects").join("show").join("edit.filmcraft");
    let resolved_media = crate::doc_path::resolve("media/a.mov", Some(&doc)).unwrap();
    let resolved_proxy = crate::doc_path::resolve("proxies/a_proxy.mov", Some(&doc)).unwrap();
    let resolve_src = |p: &str| crate::doc_path::resolve(p, Some(&doc)).ok();
    let resolve_dst = |p: &str| Some(p.to_string());

    let make_pair = |mutate_src: &dyn Fn(&mut Project, ItemId)| -> (Project, Project, ItemId, Vec<(filmcraft_project::TrackKind, usize, TrackItem)>) {
        let mut src = src_base.clone();
        src.item_mut(src_item_id).unwrap().as_media_mut().unwrap().media = MediaRef::File { path: "media/a.mov".into() };
        mutate_src(&mut src, src_item_id);

        let mut dst = Project::new("Dst");
        let mut dst_media = src_base.item(src_item_id).unwrap().as_media().unwrap().clone();
        dst_media.media = MediaRef::File { path: resolved_media.clone() };
        let dst_existing = dst.add_item("A", filmcraft_project::Label::Blue, ItemKind::Media(Box::new(dst_media)), None);

        let clips = vec![(filmcraft_project::TrackKind::Video, 0, base_clip.clone())];
        (src, dst, dst_existing, clips)
    };

    // 1. Different interpretation (frame rate override) -> must not reuse destination item.
    {
        let override_rate = filmcraft_time::FrameRate::new(24, 1);
        let (src, mut dst, dst_existing, mut clips) = make_pair(&|p, id| {
            p.item_mut(id).unwrap().as_media_mut().unwrap().interpret.frame_rate = Some(override_rate);
        });
        let res = crate::paste_across::bring_in(&mut dst, &src, &mut clips, &resolve_src, &resolve_dst, None).unwrap();
        assert_eq!(res.added.len(), 1, "different interpretation must bring in a new item");
        let pasted_id = clips[0].2.item;
        assert_ne!(pasted_id, dst_existing);
        assert_eq!(dst.item(pasted_id).unwrap().as_media().unwrap().interpret.frame_rate, Some(override_rate));
        assert_eq!(dst.item(dst_existing).unwrap().as_media().unwrap().interpret.frame_rate, None, "existing destination item untouched");
    }

    // 2. Source has a proxy while destination does not -> must bring in new item with remapped proxy.
    {
        let (src, mut dst, dst_existing, mut clips) = make_pair(&|p, id| {
            p.item_mut(id).unwrap().as_media_mut().unwrap().proxy = Some(MediaRef::File { path: "proxies/a_proxy.mov".into() });
        });
        let res = crate::paste_across::bring_in(&mut dst, &src, &mut clips, &resolve_src, &resolve_dst, None).unwrap();
        assert_eq!(res.added.len(), 1, "source proxy must bring in a new item");
        let pasted_id = clips[0].2.item;
        assert_ne!(pasted_id, dst_existing);
        assert_eq!(dst.item(pasted_id).unwrap().as_media().unwrap().proxy, Some(MediaRef::File { path: resolved_proxy.clone() }));
        assert_eq!(dst.item(dst_existing).unwrap().as_media().unwrap().proxy, None, "existing destination item untouched");
    }

    // 3. Source has a transcript while destination does not -> must preserve source transcript.
    {
        let transcript = std::sync::Arc::new(filmcraft_project::Transcript {
            language: "en".into(),
            source: "manual".into(),
            speakers: vec![filmcraft_project::Speaker { name: "Host".into() }],
            words: vec![filmcraft_project::Word::new("Hello", filmcraft_time::Tick::ZERO, filmcraft_time::Tick(1000))],
        });
        let (src, mut dst, dst_existing, mut clips) = make_pair(&|p, id| {
            p.transcripts.insert(id, transcript.clone());
        });
        let res = crate::paste_across::bring_in(&mut dst, &src, &mut clips, &resolve_src, &resolve_dst, None).unwrap();
        assert_eq!(res.added.len(), 1, "source transcript must bring in a new item");
        let pasted_id = clips[0].2.item;
        assert_ne!(pasted_id, dst_existing);
        assert_eq!(dst.transcripts.get(&pasted_id), Some(&transcript));
        assert!(!dst.transcripts.contains_key(&dst_existing), "existing destination item untouched");
    }

    // 4. Source has a narration while destination does not -> must preserve source narration.
    {
        let narration = filmcraft_project::Narration {
            text: "Welcome back.".into(),
            language: "en-US".into(),
            voice: "basic-female".into(),
            pitch: filmcraft_project::VocalPitch::Default,
            pace: 1.0,
            speech_duration: filmcraft_time::Tick(2000),
        };
        let (src, mut dst, dst_existing, mut clips) = make_pair(&|p, id| {
            p.narrations.insert(id, narration.clone());
        });
        let res = crate::paste_across::bring_in(&mut dst, &src, &mut clips, &resolve_src, &resolve_dst, None).unwrap();
        assert_eq!(res.added.len(), 1, "source narration must bring in a new item");
        let pasted_id = clips[0].2.item;
        assert_ne!(pasted_id, dst_existing);
        assert_eq!(dst.narrations.get(&pasted_id), Some(&narration));
        assert!(!dst.narrations.contains_key(&dst_existing), "existing destination item untouched");
    }

    // 5. Source has a source graphic while destination does not -> must preserve source graphic.
    {
        let graphic = filmcraft_project::SourceGraphic {
            layers: vec![filmcraft_project::graphic::new_text_layer("Title", filmcraft_geom::Vec2::new(0.0, 0.0), 48.0)],
            meta: None,
        };
        let (src, mut dst, dst_existing, mut clips) = make_pair(&|p, id| {
            p.source_graphics.insert(id, graphic.clone());
        });
        let res = crate::paste_across::bring_in(&mut dst, &src, &mut clips, &resolve_src, &resolve_dst, None).unwrap();
        assert_eq!(res.added.len(), 1, "source graphic must bring in a new item");
        let pasted_id = clips[0].2.item;
        assert_ne!(pasted_id, dst_existing);
        assert_eq!(dst.source_graphics.get(&pasted_id), Some(&graphic));
        assert!(!dst.source_graphics.contains_key(&dst_existing), "existing destination item untouched");
    }
}

#[test]
fn identical_file_media_with_matching_metadata_and_sidecars_is_reused() {
    let s = demo();
    let base_clip = s.active_sequence().unwrap().video_tracks[0].items[0].clone();
    let src_item_id = base_clip.item;

    let doc = std::env::temp_dir().join("projects").join("show").join("edit.filmcraft");
    let resolved_media = crate::doc_path::resolve("media/a.mov", Some(&doc)).unwrap();
    let resolved_proxy = crate::doc_path::resolve("proxies/a_proxy.mov", Some(&doc)).unwrap();
    let resolve_src = |p: &str| crate::doc_path::resolve(p, Some(&doc)).ok();
    let resolve_dst = |p: &str| Some(p.to_string());

    let transcript = std::sync::Arc::new(filmcraft_project::Transcript {
        language: "en".into(),
        source: "manual".into(),
        speakers: Vec::new(),
        words: vec![filmcraft_project::Word::new("Match", filmcraft_time::Tick::ZERO, filmcraft_time::Tick(500))],
    });
    let narration = filmcraft_project::Narration {
        text: "Match".into(),
        language: "en-US".into(),
        voice: "basic-female".into(),
        pitch: filmcraft_project::VocalPitch::Default,
        pace: 1.0,
        speech_duration: filmcraft_time::Tick(500),
    };

    // Case A: plain matching file media (no proxy/interpret/sidecars).
    {
        let mut src = (*s.project).clone();
        src.item_mut(src_item_id).unwrap().as_media_mut().unwrap().media = MediaRef::File { path: "media/a.mov".into() };
        let mut dst = Project::new("Dst");
        let mut dst_media = src.item(src_item_id).unwrap().as_media().unwrap().clone();
        dst_media.media = MediaRef::File { path: resolved_media.clone() };
        let dst_existing = dst.add_item("A", filmcraft_project::Label::Blue, ItemKind::Media(Box::new(dst_media)), None);
        let before = dst.items.len();

        let mut clips = vec![(filmcraft_project::TrackKind::Video, 0, base_clip.clone())];
        let res = crate::paste_across::bring_in(&mut dst, &src, &mut clips, &resolve_src, &resolve_dst, None).unwrap();
        assert!(res.added.is_empty(), "matching plain file media should be reused");
        assert_eq!(dst.items.len(), before);
        assert_eq!(clips[0].2.item, dst_existing);
    }

    // Case B: matching file media with identical resolved proxy, interpretation, transcript, and narration.
    {
        let mut src = (*s.project).clone();
        let src_m = src.item_mut(src_item_id).unwrap().as_media_mut().unwrap();
        src_m.media = MediaRef::File { path: "media/a.mov".into() };
        src_m.proxy = Some(MediaRef::File { path: "proxies/a_proxy.mov".into() });
        src_m.interpret.ignore_alpha = true;
        src.transcripts.insert(src_item_id, transcript.clone());
        src.narrations.insert(src_item_id, narration.clone());

        let mut dst = Project::new("Dst");
        let mut dst_media = src.item(src_item_id).unwrap().as_media().unwrap().clone();
        dst_media.media = MediaRef::File { path: resolved_media };
        dst_media.proxy = Some(MediaRef::File { path: resolved_proxy });
        let dst_existing = dst.add_item("A", filmcraft_project::Label::Blue, ItemKind::Media(Box::new(dst_media)), None);
        dst.transcripts.insert(dst_existing, transcript);
        dst.narrations.insert(dst_existing, narration);
        let before = dst.items.len();

        let mut clips = vec![(filmcraft_project::TrackKind::Video, 0, base_clip)];
        let res = crate::paste_across::bring_in(&mut dst, &src, &mut clips, &resolve_src, &resolve_dst, None).unwrap();
        assert!(res.added.is_empty(), "matching file media with identical proxy/interpret/transcript/narration should be reused");
        assert_eq!(dst.items.len(), before);
        assert_eq!(clips[0].2.item, dst_existing);
    }
}

#[test]
fn repeated_paste_does_not_reuse_brought_in_media_after_it_is_modified() {
    let mut s = demo();
    let clip = s.active_sequence().unwrap().video_tracks[0].items[0].clone();
    let src_rate = filmcraft_time::FrameRate::new(24, 1);
    let dst_rate = filmcraft_time::FrameRate::new(60, 1);
    let media_path = std::env::temp_dir().join("fc-repeat-paste.mov").to_string_lossy().into_owned();
    let transcript = std::sync::Arc::new(filmcraft_project::Transcript {
        language: "en".into(),
        source: "manual".into(),
        speakers: Vec::new(),
        words: vec![filmcraft_project::Word::new("Original", filmcraft_time::Tick::ZERO, filmcraft_time::Tick(1000))],
    });
    s.edit("Configure file media", |p, _| {
        let m = p.item_mut(clip.item).unwrap().as_media_mut().unwrap();
        m.media = MediaRef::File { path: media_path.clone() };
        m.interpret.frame_rate = Some(src_rate);
        p.transcripts.insert(clip.item, transcript.clone());
        Ok(())
    })
    .unwrap();
    s.execute("timeline.select", json!({"clips": [clip.id.0], "linked": false})).unwrap();
    s.execute("edit.copy", json!({})).unwrap();

    new_project(&mut s);
    s.execute("edit.paste", json!({})).unwrap();
    let first_video = &s.active_sequence().unwrap().video_tracks[0].items;
    assert_eq!(first_video.len(), 1);
    let first_item = first_video[0].item;
    assert_eq!(s.project.item(first_item).unwrap().as_media().unwrap().interpret.frame_rate, Some(src_rate));
    assert_eq!(s.project.transcripts.get(&first_item), Some(&transcript));

    // Modify the brought-in media item in the destination project, then paste again.
    s.edit("Modify brought-in item", |p, _| {
        p.item_mut(first_item).unwrap().as_media_mut().unwrap().interpret.frame_rate = Some(dst_rate);
        p.transcripts.remove(&first_item);
        Ok(())
    })
    .unwrap();

    s.execute("edit.paste", json!({})).unwrap();
    let video_clips = &s.active_sequence().unwrap().video_tracks[0].items;
    assert_eq!(video_clips.len(), 2);
    let second_item = video_clips[1].item;
    assert_ne!(second_item, first_item, "modified brought-in item must not be reused");
    assert_eq!(s.project.item(second_item).unwrap().as_media().unwrap().interpret.frame_rate, Some(src_rate));
    assert_eq!(s.project.transcripts.get(&second_item), Some(&transcript));
    assert_eq!(s.project.item(first_item).unwrap().as_media().unwrap().interpret.frame_rate, Some(dst_rate));
    assert!(!s.project.transcripts.contains_key(&first_item));
}

/// Copies the demo's first video clip after `change` edited the project it is in.
fn copy_first_clip(s: &mut Session, change: impl FnOnce(&mut Project, &TrackItem)) -> TrackItem {
    let clip = s.active_sequence().unwrap().video_tracks[0].items[0].clone();
    s.edit("Set up", |p, _| {
        change(p, &clip);
        Ok(())
    })
    .unwrap();
    s.execute("timeline.select", json!({"clips": [clip.id.0], "linked": false})).unwrap();
    s.execute("edit.copy", json!({})).unwrap();
    clip
}

#[test]
fn a_clip_whose_source_item_is_missing_stays_missing() {
    let mut s = demo();
    let clip = copy_first_clip(&mut s, |p, clip| {
        p.items.remove(&clip.item);
    });
    new_project(&mut s);
    // something unrelated under the id the clip names
    let matte = s.execute("file.newColorMatte", json!({"color": "#aa3366", "seconds": 5.0})).unwrap()["item"].as_u64().unwrap();
    s.edit("Move the matte", |p, _| {
        let mut it = p.items.remove(&ItemId(matte)).unwrap();
        it.id = clip.item;
        p.items.insert(clip.item, it);
        p.next_id = p.next_id.max(clip.item.0 + 1);
        Ok(())
    })
    .unwrap();
    s.execute("edit.paste", json!({})).unwrap();
    // the clip and its linked audio
    let pasted = clips(&s);
    assert!(!pasted.is_empty());
    assert!(pasted.iter().all(|c| s.project.item(c.item).is_none()), "the clip must not turn into the matte");
}

#[test]
fn a_lut_missing_from_the_source_does_not_become_another_one() {
    let lut =
        |id: &str, text: &str| filmcraft_project::ProjectLut { id: id.into(), name: id.into(), source_path: None, format: "cube".into(), text: text.into() };
    let mut effects = vec![filmcraft_project::find_effect("lumetri").unwrap().instance()];
    effects[0].param_mut("look_lut").unwrap().value = ParamValue::Text("lib:lut7".into());
    let src = Project::new("Src");
    let mut dst = Project::new("Dst");
    dst.luts.push(lut("lut7", "another look"));
    crate::paste_across::bring_in_luts(&mut dst, &src, &mut effects).unwrap();
    let ParamValue::Text(reference) = &effects[0].param("look_lut").unwrap().value else { panic!("a LUT reference") };
    let id = reference.strip_prefix("lib:").unwrap();
    assert!(!dst.luts.iter().any(|l| l.id == id), "{reference} names a LUT of the destination");
}

#[test]
fn layers_keep_a_track_each_where_the_sequence_has_fewer() {
    let mut s = demo();
    let q = s.active_sequence().unwrap().clone();
    let under = q.video_tracks[0].items[0].clone();
    // the same clip again, at the same time, on V2
    let seq = s.state.active_sequence.unwrap();
    s.edit("Layer", |p, _| {
        let id = p.alloc_id();
        let q = p.sequence_mut(seq).unwrap();
        q.video_tracks[1].items = vec![TrackItem { id: filmcraft_project::ClipId(id), name: "over".into(), link: None, ..under.clone() }];
        Ok(())
    })
    .unwrap();
    let over = s.active_sequence().unwrap().video_tracks[1].items[0].id;
    s.execute("timeline.select", json!({"clips": [under.id.0, over.0], "linked": false})).unwrap();
    s.execute("edit.copy", json!({})).unwrap();
    for (tracks, want) in [(1, 2), (0, 2)] {
        new_project(&mut s);
        let seq = s.state.active_sequence.unwrap();
        s.edit("Fewer tracks", |p, _| {
            p.sequence_mut(seq).unwrap().video_tracks.truncate(tracks);
            Ok(())
        })
        .unwrap();
        s.execute("edit.paste", json!({})).unwrap();
        let q = s.active_sequence().unwrap();
        assert_eq!(q.video_tracks.len(), want);
        assert_eq!(q.video_tracks.iter().map(|t| t.items.len()).collect::<Vec<_>>(), [1, 1], "both layers, from {tracks} track(s)");
        assert_eq!(q.video_tracks[1].items[0].name, "over");
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(s.active_sequence().unwrap().video_tracks.len(), tracks, "one undo step takes the tracks away too");
    }
    // clips that follow each other still share the only track
    let mut s = demo();
    let row = s.active_sequence().unwrap().video_tracks[0].items[..2].iter().map(|c| c.id.0).collect::<Vec<_>>();
    s.execute("timeline.select", json!({"clips": row, "linked": false})).unwrap();
    s.execute("edit.copy", json!({})).unwrap();
    new_project(&mut s);
    let seq = s.state.active_sequence.unwrap();
    s.edit("One track", |p, _| {
        p.sequence_mut(seq).unwrap().video_tracks.truncate(1);
        Ok(())
    })
    .unwrap();
    s.execute("edit.paste", json!({})).unwrap();
    assert_eq!(s.active_sequence().unwrap().video_tracks.len(), 1);
}

#[test]
fn a_nest_changed_since_the_last_paste_is_brought_in_again() {
    let mut s = demo();
    let first: Vec<u64> = s.active_sequence().unwrap().video_tracks[0].items[..2].iter().map(|c| c.id.0).collect();
    s.execute("timeline.select", json!({"clips": first, "linked": false})).unwrap();
    s.execute("clip.nest", json!({"name": "Nest"})).unwrap();
    let nest = clips(&s).into_iter().find(|c| s.project.sequence(c.item).is_some()).unwrap().id;
    s.execute("timeline.select", json!({"clips": [nest.0], "linked": false})).unwrap();
    s.execute("edit.copy", json!({})).unwrap();
    new_project(&mut s);
    let target = s.state.active_sequence.unwrap();
    let nests = |s: &Session| s.project.sequence(target).unwrap().video_tracks[0].items.iter().map(|c| c.item).collect::<Vec<_>>();
    s.execute("edit.paste", json!({})).unwrap();
    s.execute("edit.paste", json!({})).unwrap();
    let before = nests(&s);
    assert_eq!(before.len(), 2);
    assert_eq!(before[0], before[1], "an untouched nest is reused");
    let inside = |s: &Session, id: ItemId| s.project.sequence(id).unwrap().video_tracks[0].items.len();
    let whole = inside(&s, before[0]);
    s.edit("Change the nest", |p, _| {
        p.sequence_mut(before[0]).unwrap().video_tracks[0].items.pop();
        Ok(())
    })
    .unwrap();
    s.execute("edit.paste", json!({})).unwrap();
    let after = nests(&s);
    assert_ne!(after[2], before[0], "the changed nest is not what was copied");
    assert_eq!((inside(&s, before[0]), inside(&s, after[2])), (whole - 1, whole));
}

#[test]
fn a_nest_whose_lut_was_removed_is_brought_in_again() {
    let dir = unique_temp_dir("nest-lut");
    let cube = dir.join("look.cube");
    std::fs::write(&cube, "LUT_3D_SIZE 2\n0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n").unwrap();
    let mut s = demo();
    let clip = s.active_sequence().unwrap().video_tracks[0].items[0].id;
    s.execute("lumetri.setLook", json!({"clip": clip.0, "path": cube.to_string_lossy()})).unwrap();
    s.execute("timeline.select", json!({"clips": [clip.0], "linked": false})).unwrap();
    s.execute("clip.nest", json!({"name": "Nest"})).unwrap();
    let nest = clips(&s).into_iter().find(|c| s.project.sequence(c.item).is_some()).unwrap().id;
    s.execute("timeline.select", json!({"clips": [nest.0], "linked": false})).unwrap();
    s.execute("edit.copy", json!({})).unwrap();
    new_project(&mut s);
    let look = |s: &Session, nest: ItemId| {
        let inside = &s.project.sequence(nest).unwrap().video_tracks[0].items[0];
        let ParamValue::Text(look) = &inside.effect("lumetri").unwrap().param("look_lut").unwrap().value else { panic!("a LUT reference") };
        look.strip_prefix("lib:").unwrap().to_string()
    };
    s.execute("edit.paste", json!({})).unwrap();
    let first = clips(&s)[0].item;
    let removed = look(&s, first);
    s.execute("lut.remove", json!({"id": removed})).unwrap();
    s.execute("edit.paste", json!({})).unwrap();
    let second = clips(&s).iter().map(|c| c.item).find(|i| *i != first).expect("a fresh nest");
    let id = look(&s, second);
    assert!(s.project.luts.iter().any(|l| l.id == id), "the second nest has its look");
    assert_eq!(look(&s, first), removed, "the first nest is left as it was");
    // with its LUT there, the fresh one is reused
    s.execute("edit.paste", json!({})).unwrap();
    assert_eq!(clips(&s).iter().map(|c| c.item).collect::<BTreeSet<_>>(), BTreeSet::from([first, second]));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_refused_paste_leaves_a_saved_project_clean() {
    let mut s = demo();
    copy_first_clip(&mut s, |_, _| {});
    new_project(&mut s);
    let seq = s.state.active_sequence.unwrap();
    s.edit("Lock", |p, _| {
        p.sequence_mut(seq).unwrap().video_tracks.iter_mut().for_each(|t| t.locked = true);
        Ok(())
    })
    .unwrap();
    for saved in [true, false] {
        s.saved_revision = if saved { s.revision } else { 0 };
        let before = s.project.items.len();
        assert!(s.execute("edit.paste", json!({})).is_err(), "the track is locked");
        assert_eq!(s.project.items.len(), before);
        assert_eq!(s.is_dirty(), !saved, "as it was before the paste");
    }
}

#[test]
fn a_refused_proxy_does_not_stand_in_the_way_of_the_same_path_here() {
    let path = "relative/proxy.mov";
    let mut s = demo();
    copy_first_clip(&mut s, |p, clip| {
        p.item_mut(clip.item).and_then(|i| i.as_media_mut()).unwrap().proxy = Some(MediaRef::File { path: path.into() });
    });
    s.state.clipboard_source.as_mut().unwrap().stored_paths.insert(path.into(), None);
    s.execute("file.openDemoProject", json!({"force": true})).unwrap();
    // this project uses the path itself, and may
    let own = s.project.items.values().find(|i| i.as_media().is_some()).unwrap().id;
    s.edit("Use the path", |p, _| {
        p.item_mut(own).unwrap().as_media_mut().unwrap().media = MediaRef::File { path: path.into() };
        Ok(())
    })
    .unwrap();
    s.execute("edit.paste", json!({})).unwrap();
    assert!(s.media.follow(path).is_ok(), "the path still opens here");
}

#[test]
fn a_refused_relative_path_stays_offline_after_a_save() {
    let mut s = demo();
    copy_first_clip(&mut s, |p, clip| {
        p.item_mut(clip.item).and_then(|i| i.as_media_mut()).unwrap().media = MediaRef::File { path: "relative/a.mov".into() };
    });
    // the source holds the path as a document without a file does
    let source = s.state.clipboard_source.as_mut().unwrap();
    source.stored_paths.insert("relative/a.mov".into(), None);
    let dir = unique_temp_dir("refused-save");
    std::fs::create_dir_all(dir.join("relative")).unwrap();
    std::fs::write(dir.join("relative/a.mov"), b"another file").unwrap();
    new_project(&mut s);
    s.execute("edit.paste", json!({})).unwrap();
    s.execute("edit.paste", json!({})).unwrap();
    let items: BTreeSet<ItemId> = clips(&s).iter().map(|c| c.item).collect();
    assert_eq!(items.len(), 1, "the second paste reuses the item");
    let file = dir.join("b.fcproj").to_string_lossy().into_owned();
    s.execute("file.saveAs", json!({"path": file})).unwrap();
    s.execute("file.open", json!({"path": file})).unwrap();
    let item = clips(&s)[0].item;
    assert!(s.project.item(item).unwrap().as_media().unwrap().offline, "it does not become the file beside the saved project");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_running_export_keeps_the_refusals_of_the_project_it_started_in() {
    for command in ["file.closeProject", "file.newProject", "file.openDemoProject"] {
        let mut s = demo();
        s.media.add_stored_paths(["relative/a.mov".to_string()], None);
        let exporting = s.media.clone();
        s.execute(command, json!({"force": true})).unwrap();
        assert!(exporting.follow("relative/a.mov").is_err(), "{command}: the export's pool");
        assert!(!s.media.has_stored_path("relative/a.mov"), "{command}: the new document's pool");
    }
}

#[test]
fn paste_attributes_refuses_to_run_past_the_last_id() {
    let mut s = demo();
    copy_first_clip(&mut s, |p, clip| {
        let marker = filmcraft_project::Marker {
            url: String::new(),
            author: String::new(),
            custom_color: None,
            id: filmcraft_project::MarkerId(p.alloc_id()),
            start: filmcraft_time::Tick::ZERO,
            duration: filmcraft_time::Tick::ZERO,
            name: String::new(),
            comment: String::new(),
            kind: filmcraft_project::MarkerKind::Comment,
            color: filmcraft_project::Label::Green,
        };
        for q in p.items.values_mut().filter_map(|i| i.as_sequence_mut()) {
            if let Some((_, it)) = q.find_item_mut(clip.id) {
                it.markers = vec![marker.clone(), filmcraft_project::Marker { name: "two".into(), ..marker.clone() }];
            }
        }
    });
    s.execute("file.openDemoProject", json!({"force": true})).unwrap();
    let target = s.active_sequence().unwrap().video_tracks[0].items[1].id;
    s.edit("Few ids left", |p, _| {
        p.next_id = Project::MAX_NEXT_ID - 1;
        Ok(())
    })
    .unwrap();
    let before = s.project.clone();
    assert!(s.execute("edit.pasteAttributes", json!({"clips": [target.0], "markers": true})).is_err());
    assert_eq!(*s.project, *before, "nothing changed");
}

#[test]
fn the_paste_attributes_choice_stays_with_the_clipboard() {
    let mut s = demo();
    copy_all(&mut s);
    s.state.attribute_choice = Some(json!({"motion": true}));
    new_project(&mut s);
    assert_eq!(s.state.attribute_choice, Some(json!({"motion": true})));
    s.execute("file.openDemoProject", json!({"force": true})).unwrap();
    copy_all(&mut s);
    assert_eq!(s.state.attribute_choice, None, "until the next copy");
}
