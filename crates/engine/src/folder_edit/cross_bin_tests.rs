use super::*;
use crate::media_test_util::make_movie_at;
use filmcraft_media::DemoScene;
use filmcraft_project::{BinId, ItemId, ParamValue};
use filmcraft_time::FrameRate;
use std::path::PathBuf;

/// Save `s` as a standard project, pack it into a folder and open that folder.
fn to_folder(s: &mut Session, dir: &Path) -> (PathBuf, Session) {
    let standard = dir.join("Feature.fcproj");
    s.execute("file.save", json!({"path": standard})).unwrap();
    let folder = dir.join("Feature");
    filmcraft_format::project_folder::pack(&standard, &folder, filmcraft_format::atomic_write_new).unwrap();
    let path = folder.join("project.fcmod");
    let s = reopen(&path);
    (path, s)
}

fn reopen(path: &Path) -> Session {
    let mut s = Session::local_folder_editor();
    s.execute("file.open", json!({"path": path})).unwrap();
    s
}

fn bin(s: &mut Session, name: &str) -> BinId {
    BinId(s.execute("file.newBin", json!({"name": name})).unwrap()["bin"].as_u64().unwrap())
}

fn save_bin(s: &mut Session, b: BinId) -> std::result::Result<Value, String> {
    s.execute("project.saveBin", json!({"bin": b})).map_err(|e| e.to_string())
}

fn first_seq(p: &Project) -> ItemId {
    p.sequences().next().unwrap().id
}

fn refused(s: &mut Session, path: &Path, bin: BinId, message: &str) {
    let before = std::fs::read(path).unwrap();
    let err = save_bin(s, bin).unwrap_err();
    assert!(err.contains(message), "{err}");
    assert_eq!(std::fs::read(path).unwrap(), before);
    assert!(s.is_dirty());
}

#[test]
fn relink_and_aligned_cut_require_one_save() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let media = dir.join("Media");
    std::fs::create_dir_all(&media).unwrap();
    let file = media.join("A001.mxf");
    make_movie_at(&file, DemoScene::Aurora, 64, 36, FrameRate::FPS_24, 48, 24 * 3600);
    let edl = "TITLE: CUT\nFCM: NON-DROP FRAME\n\n001  A001     V     C        01:00:01:00 01:00:01:12 01:00:00:00 01:00:00:12\n* FROM CLIP NAME: A001.mxf\n";
    std::fs::create_dir_all(dir.join("Edit")).unwrap();
    std::fs::write(dir.join("Edit/cut.edl"), edl).unwrap();
    let mut s = Session::default();
    s.execute("file.import", json!({"paths": [dir.join("Edit/cut.edl")]})).unwrap();
    let (rushes, cuts) = (bin(&mut s, "Rushes"), bin(&mut s, "Cuts"));
    let seq = first_seq(&s.project);
    let item = s.project.sequence(seq).unwrap().video_tracks[0].items[0].item;
    s.execute("project.moveToBin", json!({"items": [item], "bin": rushes})).unwrap();
    s.execute("project.moveToBin", json!({"items": [seq], "bin": cuts})).unwrap();

    let independent = bin(&mut s, "Independent");
    let (path, mut s) = to_folder(&mut s, dir);
    let source_in = |s: &Session| s.project.sequence(seq).unwrap().video_tracks[0].items[0].source_in;
    let before = source_in(&s);
    s.execute("media.relink", json!({"item": item.0, "path": file, "alignTimecode": true, "match": {"duration": false, "metadata": false}})).unwrap();

    assert_eq!(FrameRate::FPS_24.frame_at(source_in(&s)), 24);
    s.execute("project.renameBin", json!({"bin":independent,"name":"Unrelated edit"})).unwrap();
    save_bin(&mut s, independent).unwrap();
    assert_eq!(reopen(&path).project.root.find_bin(independent).unwrap().name, "Unrelated edit");
    for id in [rushes, cuts] {
        refused(&mut s, &path, id, "whole project");
        assert_eq!(source_in(&reopen(&path)), before);
    }
    s.execute("file.save", json!({})).unwrap();
    let disk = reopen(&path);
    assert_eq!(FrameRate::FPS_24.frame_at(source_in(&disk)), 24);
    assert!(!disk.project.item(item).unwrap().as_media().unwrap().offline);
}

#[test]
fn corrected_still_and_anchor_require_one_save() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let png = dir.join("photo.png");
    crate::still_migration_tests::oriented_png(&png, 40, 20, 6);
    let mut s = Session::default();
    let item = ItemId(s.execute("file.import", json!({"paths": [png]})).unwrap()["items"][0].as_u64().unwrap());
    s.edit("legacy size", |p, _| {
        let v = p.item_mut(item).unwrap().as_media_mut().unwrap().info.video.as_mut().unwrap();
        (v.width, v.height) = (40, 20);
        Ok(())
    })
    .unwrap();
    s.execute("file.newSequence", json!({"video": 1, "audio": 0})).unwrap();
    s.execute("timeline.place", json!({"item": item.0, "track": "V1", "seconds": 0.0})).unwrap();
    let seq = first_seq(&s.project);
    // a deliberate off-centre anchor, (5, 3) of the 40 x 20 picture
    s.edit("anchor", |p, _| {
        let clip = &mut p.sequence_mut(seq).unwrap().video_tracks[0].items[0];
        let e = clip.effects.iter_mut().find(|e| e.effect == "motion").unwrap();
        e.param_mut("anchor").unwrap().value = ParamValue::Vec2(filmcraft_geom::Vec2::new(5.0, 3.0));
        Ok(())
    })
    .unwrap();
    let (photos, cuts) = (bin(&mut s, "Photos"), bin(&mut s, "Cuts"));
    s.execute("project.moveToBin", json!({"items": [item], "bin": photos})).unwrap();
    s.execute("project.moveToBin", json!({"items": [seq], "bin": cuts})).unwrap();

    let (path, mut s) = to_folder(&mut s, dir);
    let check = |s: &Session| {
        let v = s.project.item(item).unwrap().as_media().unwrap().info.video.clone().unwrap();
        let a = s.project.sequence(seq).unwrap().video_tracks[0].items[0].effect("motion").unwrap().param("anchor").unwrap().value.clone();

        assert_eq!((v.width, v.height), (20, 40));
        assert_eq!(a, ParamValue::Vec2(filmcraft_geom::Vec2::new(17.0, 5.0)));
    };
    for id in [photos, cuts] {
        s.execute("project.renameBin", json!({"bin":id,"name":"Renamed"})).unwrap();
        refused(&mut s, &path, id, "whole project");
        check(&reopen(&path));
    }
    s.execute("file.save", json!({})).unwrap();
    check(&reopen(&path));
    s.execute("project.renameBin", json!({"bin":photos,"name":"Ready"})).unwrap();
    save_bin(&mut s, photos).unwrap();
}

#[test]
fn first_title_explains_why_a_full_save_is_needed() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let mut s = Session::default();
    let cuts = bin(&mut s, "Cuts");
    s.execute("file.newSequence", json!({"video": 1, "audio": 0})).unwrap();
    let seq = first_seq(&s.project);
    s.execute("project.moveToBin", json!({"items": [seq], "bin": cuts})).unwrap();
    let (path, mut s) = to_folder(&mut s, dir);
    s.execute("sequence.open", json!({"item": seq})).unwrap();
    s.execute("graphics.newText", json!({"text": "Title"})).unwrap();

    refused(&mut s, &path, cuts, "graphic source");
    s.execute("file.save", json!({})).unwrap();
    s.execute("graphics.newText", json!({"text": "Second title"})).unwrap();

    save_bin(&mut s, cuts).unwrap();
    assert_eq!(reopen(&path).project.sequence(seq), s.project.sequence(seq));
}

#[test]
fn an_existing_orphan_subclip_allows_unrelated_saves() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let file = dir.join("A001.mov");
    crate::media_test_util::make_movie(&file, DemoScene::Aurora, 64, 36, 48);
    let mut s = Session::default();
    let item = s.execute("file.import", json!({"paths": [file]})).unwrap()["items"][0].as_u64().unwrap();
    s.execute("clip.makeSubclip", json!({"item": item, "startFrame": 5, "endFrame": 20})).unwrap();

    let a = bin(&mut s, "Unrelated");
    let (path, mut s) = to_folder(&mut s, dir);
    s.execute("project.delete", json!({"items": [item]})).unwrap();
    s.execute("file.save", json!({})).unwrap();
    s.execute("project.renameBin", json!({"bin": a, "name": "After"})).unwrap();

    save_bin(&mut s, a).unwrap();
    assert_eq!(reopen(&path).project.root.find_bin(a).unwrap().name, "After");
}

#[test]
fn a_saved_picture_only_nest_allows_further_edits() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let file = dir.join("A001.mov");
    crate::media_test_util::make_movie(&file, DemoScene::Aurora, 64, 36, 48);
    for locked in [false, true] {
        let mut s = Session::default();
        let item = s.execute("file.import", json!({"paths": [file]})).unwrap()["items"][0].as_u64().unwrap();
        let (cuts, nests) = (bin(&mut s, "Cuts"), bin(&mut s, "Nests"));
        s.execute("file.newSequence", json!({"video": 1, "audio": 1})).unwrap();
        let seq = first_seq(&s.project);
        s.execute("project.moveToBin", json!({"items": [seq], "bin": cuts})).unwrap();
        s.execute("timeline.place", json!({"item": item, "track": "V1", "seconds": 0.0})).unwrap();
        let sub = dir.join(format!("locked-{locked}"));
        std::fs::create_dir_all(&sub).unwrap();
        let (path, mut s) = to_folder(&mut s, &sub);
        s.execute("sequence.open", json!({"item": seq})).unwrap();
        let q = s.project.sequence(seq).unwrap();
        let v = q.video_tracks[0].items[0].clone();
        if locked {
            let t = q.audio_tracks[0].id;
            s.edit("Lock", |p, _| {
                p.sequence_mut(seq).unwrap().track_mut(t).unwrap().locked = true;
                Ok(())
            })
            .unwrap();
        } else {
            s.execute("sequence.linkedSelection", json!({"on": false})).unwrap();
        }
        s.execute("timeline.select", json!({"clips": [v.id]})).unwrap();

        let r = s.execute("clip.nest", json!({"name": "Nest"})).unwrap();
        let nest = ItemId(r["sequence"].as_u64().unwrap());
        s.execute("project.moveToBin", json!({"items": [nest], "bin": nests})).unwrap();
        s.execute("file.save", json!({})).unwrap();

        trim(&mut s, seq);
        save_bin(&mut s, cuts).unwrap();
        assert_eq!(reopen(&path).project.sequence(seq), s.project.sequence(seq));

        if !locked {
            // The saved sound and nested picture share a link number. Removing
            // sound in Cuts does not transfer ownership of any clip to Nests.
            s.execute("sequence.open", json!({"item": seq})).unwrap();
            let sound = s.project.sequence(seq).unwrap().audio_tracks[0].items[0].id;
            s.execute("timeline.select", json!({"clips": [sound]})).unwrap();
            s.execute("edit.clear", json!({})).unwrap();
            assert!(s.project.sequence(seq).unwrap().audio_tracks[0].items.is_empty());
            trim(&mut s, nest);
            save_bin(&mut s, nests).unwrap();
            let disk = reopen(&path);
            assert_eq!(disk.project.sequence(nest), s.project.sequence(nest));
            assert_eq!(disk.project.sequence(seq).unwrap().audio_tracks[0].items[0].id, sound);
            assert_eq!(s.execute("project.binStatus", json!({})).unwrap()["dirtyBins"], json!([cuts]));
        }
    }
}

#[test]
fn shared_graphic_and_its_copies_require_one_save() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let mut s = Session::default();
    let (reel1, reel2) = (bin(&mut s, "Reel 1"), bin(&mut s, "Reel 2"));
    let mut seqs = Vec::new();
    for b in [reel1, reel2] {
        s.execute("file.newSequence", json!({"video":1,"audio":0})).unwrap();
        let id = s.state.active_sequence.unwrap();
        s.execute("project.moveToBin", json!({"items": [id], "bin": b})).unwrap();
        seqs.push(id);
    }
    s.execute("sequence.open", json!({"item": seqs[0]})).unwrap();
    s.execute("graphics.newText", json!({"text": "Draft"})).unwrap();
    let clip = |p: &Project, q: ItemId| p.sequence(q).unwrap().video_tracks.iter().flat_map(|t| &t.items).next().unwrap().clone();
    let c1 = clip(&s.project, seqs[0]).id;
    let g = s.execute("graphics.upgradeToSourceGraphic", json!({"clip": c1})).unwrap()["item"].as_u64().unwrap();
    s.execute("sequence.open", json!({"item": seqs[1]})).unwrap();
    s.execute("timeline.place", json!({"item": g, "track": "V1", "seconds": 0.0})).unwrap();
    let c2 = clip(&s.project, seqs[1]).id;
    let (path, mut s) = to_folder(&mut s, dir);
    let text = |fx: &[filmcraft_project::EffectInstance]| match &fx.iter().find(|e| e.effect == "graphic_text").unwrap().params["text"].value {
        ParamValue::Text(t) => t.clone(),
        v => format!("{v:?}"),
    };
    s.execute("sequence.open", json!({"item": seqs[0]})).unwrap();
    s.execute("graphics.setText", json!({"clip": c1, "text": "Final"})).unwrap();

    for id in [reel1, reel2, s.project.root.id] {
        refused(&mut s, &path, id, "whole project");
    }
    s.execute("file.save", json!({})).unwrap();
    let mut d = reopen(&path);
    d.execute("sequence.open", json!({"item": seqs[1]})).unwrap();
    d.execute("graphics.set", json!({"clip": c2, "props": {"size": 60}})).unwrap();

    for id in seqs {
        assert_eq!(text(&clip(&d.project, id).effects), "Final");
    }
    assert_eq!(text(&d.project.source_graphics[&ItemId(g)].layers), "Final");
}

#[test]
fn a_background_read_does_not_leave_unsaved_edits() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let file = dir.join("photo.png");
    crate::still_migration_tests::oriented_png(&file, 40, 20, 1);
    let mut s = Session::default();
    let item = s.execute("file.import", json!({"paths": [file]})).unwrap()["items"][0].as_u64().unwrap();
    let (rushes, cuts) = (bin(&mut s, "Rushes"), bin(&mut s, "Cuts"));
    s.execute("project.moveToBin", json!({"items": [item], "bin": rushes})).unwrap();
    let (_, mut s) = to_folder(&mut s, dir);
    s.execute("media.refreshChanged", json!({})).unwrap();
    crate::still_migration_tests::oriented_png(&file, 60, 20, 1);
    let timestamp = std::time::SystemTime::now() + std::time::Duration::from_secs(10);
    std::fs::File::options().write(true).open(&file).unwrap().set_modified(timestamp).unwrap();

    assert_eq!(s.execute("media.refreshChanged", json!({})).unwrap()["refreshed"], json!([item]));
    assert!(!s.is_dirty());
    s.execute("project.renameBin", json!({"bin": cuts, "name": "New"})).unwrap();

    save_bin(&mut s, cuts).unwrap();
    assert!(!s.is_dirty());
    s.execute("project.renameBin", json!({"bin":cuts,"name":"Second edit"})).unwrap();
    s.edit("Rename source", |p, _| {
        p.item_mut(ItemId(item)).unwrap().name = "Changed".into();
        Ok(())
    })
    .unwrap();
    save_bin(&mut s, cuts).unwrap();
    assert!(s.is_dirty());
    assert_eq!(s.execute("project.binStatus", json!({})).unwrap()["dirtyBins"], json!([rushes]));
}

#[test]
fn a_saved_pasted_clip_marker_allows_further_edits() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let mut s = Session::default();
    let (a, b) = (bin(&mut s, "Reel 1"), bin(&mut s, "Reel 2"));
    let matte = s.execute("file.newColorMatte", json!({"color":"#3377bb","width":64,"height":36,"seconds":2.0})).unwrap()["item"].clone();
    let mut seqs = vec![];
    for b in [a, b] {
        s.execute("file.newSequence", json!({"video": 1, "audio": 0})).unwrap();
        let q = s.state.active_sequence.unwrap();
        s.execute("project.moveToBin", json!({"items": [q], "bin": b})).unwrap();
        seqs.push(q);
    }
    s.execute("sequence.open", json!({"item": seqs[0]})).unwrap();
    let clip = s.execute("timeline.place", json!({"item": matte, "track": "V1", "seconds": 0.0})).unwrap()["clips"][0].as_u64().unwrap();
    // as an FCPXML import stores a marker on a clip
    s.edit("Clip marker", |p, _| {
        let id = filmcraft_project::MarkerId(p.alloc_id());
        let m: filmcraft_project::Marker =
            serde_json::from_value(json!({"id": id, "start": 0, "duration": 0, "name": "Note", "comment": "", "kind": "Comment", "color": "Green"})).unwrap();
        p.sequence_mut(seqs[0]).unwrap().video_tracks[0].items[0].markers.push(m);
        Ok(())
    })
    .unwrap();
    s.execute("timeline.select", json!({"clips": [clip]})).unwrap();
    s.execute("edit.copy", json!({})).unwrap();
    s.execute("sequence.open", json!({"item": seqs[1]})).unwrap();
    s.execute("edit.paste", json!({})).unwrap();
    let (path, mut s) = to_folder(&mut s, dir);
    trim(&mut s, seqs[1]);

    save_bin(&mut s, b).unwrap();
    assert_eq!(reopen(&path).project.sequence(seqs[1]), s.project.sequence(seqs[1]));
}

fn trim(s: &mut Session, q: ItemId) {
    s.edit("Trim", |p, _| {
        p.sequence_mut(q).unwrap().start_timecode += 1;
        Ok(())
    })
    .unwrap();
}

#[test]
fn saving_an_untouched_bin_does_not_publish_allocations() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let mut s = Session::default();
    let (a, b) = (bin(&mut s, "A"), bin(&mut s, "B"));
    let (path, mut s) = to_folder(&mut s, dir);
    let mut other = reopen(&path);
    s.execute("file.newBin", json!({"name": "New", "parent": b})).unwrap();

    let before = std::fs::read(&path).unwrap();
    let result = save_bin(&mut s, a).unwrap();
    assert_eq!(result["bytes"], 0);
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert!(s.is_dirty());
    other.execute("project.renameBin", json!({"bin": a, "name": "X"})).unwrap();

    save_bin(&mut other, a).unwrap();
}

#[test]
fn relinking_a_script_take_saves_its_identity_and_media_together() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a.mov");
    let replacement = dir.path().join("other.mov");
    crate::media_test_util::make_movie(&file, DemoScene::Aurora, 64, 36, 12);
    crate::media_test_util::make_movie(&replacement, DemoScene::Dunes, 64, 36, 12);
    let mut s = Session::default();
    let source = ItemId(s.execute("file.import", json!({"paths":[file]})).unwrap()["items"][0].as_u64().unwrap());
    let script = ItemId(s.execute("script.importText", json!({"name":"Script","text":"A line"})).unwrap()["item"].as_u64().unwrap());
    let line = s.project.item(script).unwrap().as_script().unwrap().lines[0].id.0;
    let take = s.execute("script.addTake", json!({"item":script,"source":source,"startLine":line,"endLine":line})).unwrap()["take"].as_u64().unwrap();
    s.execute("script.addMark", json!({"item":script,"take":take,"line":line,"sourceTime":0})).unwrap();
    let (rushes, scripts) = (bin(&mut s, "Rushes"), bin(&mut s, "Scripts"));
    for (item, owner) in [(source, rushes), (script, scripts)] {
        s.execute("project.moveToBin", json!({"items":[item],"bin":owner})).unwrap();
    }
    let (path, mut s) = to_folder(&mut s, dir.path());
    let identity = |s: &Session| s.project.item(script).unwrap().as_script().unwrap().take(filmcraft_project::ScriptTakeId(take)).unwrap().source_identity;
    let before = identity(&s);
    s.execute("media.relink", json!({"item":source,"path":replacement,"force":true,"confirmScriptSameFootage":true,"relinkOthers":false})).unwrap();
    assert_ne!(identity(&s), before);
    for id in [rushes, scripts] {
        refused(&mut s, &path, id, "whole project");
    }
    s.execute("file.save", json!({})).unwrap();
    let disk = reopen(&path);
    assert_eq!(identity(&disk), identity(&s));
    assert_eq!(identity(&disk), disk.project.item(source).unwrap().as_media().unwrap().identity);
}

fn new_cut(s: &mut Session, owner: BinId) -> ItemId {
    s.execute("file.newSequence", json!({"video": 1, "audio": 0})).unwrap();
    let id = s.state.active_sequence.unwrap();
    s.execute("project.moveToBin", json!({"items": [id], "bin": owner})).unwrap();
    id
}

fn folder_with_cut(dir: &Path, file: &Path) -> (PathBuf, Session, BinId, BinId, ItemId, ItemId) {
    let mut s = Session::default();
    let (rushes, cuts) = (bin(&mut s, "Rushes"), bin(&mut s, "Cuts"));
    let source = ItemId(s.execute("file.import", json!({"paths": [file]})).unwrap()["items"][0].as_u64().unwrap());
    s.execute("project.moveToBin", json!({"items": [source], "bin": rushes})).unwrap();
    let seq = new_cut(&mut s, cuts);
    s.execute("timeline.place", json!({"item": source, "track": "V1", "seconds": 0.0})).unwrap();
    let (path, mut s) = to_folder(&mut s, dir);
    s.execute("sequence.open", json!({"item": seq})).unwrap();
    (path, s, rushes, cuts, source, seq)
}

fn clear_video(s: &mut Session, seq: ItemId) {
    let clip = s.project.sequence(seq).unwrap().video_tracks[0].items[0].id;
    s.execute("timeline.select", json!({"clips": [clip]})).unwrap();
    s.execute("edit.clear", json!({})).unwrap();
    assert!(s.project.sequence(seq).unwrap().video_tracks[0].items.is_empty());
}

enum Removal {
    Clip,
    Cut,
    Replace,
}

fn relink_then_remove(what: Removal) {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (dir.path().join("a.mxf"), dir.path().join("b.mxf"));
    let rate = FrameRate::FPS_24;
    make_movie_at(&a, DemoScene::Aurora, 64, 36, rate, 48, 86400);
    make_movie_at(&b, DemoScene::Aurora, 64, 36, rate, 96, 86376);
    let (path, mut s, rushes, cuts, source, seq) = folder_with_cut(dir.path(), &a);
    let first_frame = |s: &Session| {
        let clip = &s.project.sequence(seq).unwrap().video_tracks[0].items[0];
        s.project.item(clip.item).unwrap().as_media().unwrap().info.start_timecode.unwrap() + rate.frame_at(clip.source_in)
    };
    assert_eq!(first_frame(&s), 86400);
    s.execute("media.relink", json!({"item":source,"path":b,"alignTimecode":true,"force":true,"relinkOthers":false})).unwrap();
    assert_eq!(first_frame(&s), 86400);
    assert_eq!(rate.frame_at(s.project.sequence(seq).unwrap().video_tracks[0].items[0].source_in), 24);
    match what {
        Removal::Clip => clear_video(&mut s, seq),
        Removal::Cut => {
            s.execute("project.delete", json!({"items":[seq]})).unwrap();
            assert!(s.project.sequence(seq).is_none());
        }
        Removal::Replace => {
            let matte = s.execute("file.newColorMatte", json!({"color":"#3377bb","width":64,"height":36,"seconds":2.0})).unwrap()["item"].clone();
            s.execute("timeline.place", json!({"item": matte,"track":"V1","seconds":0.0})).unwrap();
            assert!(s.project.sequence(seq).unwrap().video_tracks[0].items.iter().all(|c| c.item != source));
        }
    }
    // Rushes alone would change the old clip on disk. Removing its use first is safe.
    refused(&mut s, &path, rushes, "whole project");
    assert_eq!(first_frame(&reopen(&path)), 86400);
    if !matches!(what, Removal::Replace) {
        save_bin(&mut s, cuts).unwrap();
        save_bin(&mut s, rushes).unwrap();
    } else {
        // The newly created matte is also in the root.
        s.execute("file.save", json!({})).unwrap();
    }
    let disk = reopen(&path);
    assert_eq!(disk.project.sequence(seq), s.project.sequence(seq));
    assert_eq!(disk.project.item(source).unwrap().as_media().unwrap().info.start_timecode, Some(86376));
}

#[test]
fn removing_a_clip_does_not_detach_its_saved_cut_from_a_relink() {
    relink_then_remove(Removal::Clip);
}

#[test]
fn removing_a_cut_does_not_detach_its_saved_clips_from_a_relink() {
    relink_then_remove(Removal::Cut);
}

#[test]
fn replacing_a_clip_does_not_detach_its_saved_cut_from_a_relink() {
    relink_then_remove(Removal::Replace);
}

#[test]
fn removing_a_graphic_copy_keeps_its_saved_text_in_sync() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = Session::default();
    let (a, b) = (bin(&mut s, "A"), bin(&mut s, "B"));
    let first = new_cut(&mut s, a);
    s.execute("graphics.newText", json!({"text":"Draft"})).unwrap();
    let clip = s.project.sequence(first).unwrap().video_tracks[0].items[0].id;
    let source = ItemId(s.execute("graphics.upgradeToSourceGraphic", json!({"clip":clip})).unwrap()["item"].as_u64().unwrap());
    s.execute("project.moveToBin", json!({"items":[source],"bin":a})).unwrap();
    let second = new_cut(&mut s, b);
    s.execute("timeline.place", json!({"item":source,"track":"V1","seconds":0.0})).unwrap();
    let (path, mut s) = to_folder(&mut s, dir.path());
    s.execute("sequence.open", json!({"item":first})).unwrap();
    s.execute("graphics.setText", json!({"clip":clip,"text":"Final"})).unwrap();
    s.execute("sequence.open", json!({"item":second})).unwrap();
    clear_video(&mut s, second);
    refused(&mut s, &path, a, "whole project");
    save_bin(&mut s, b).unwrap();
    save_bin(&mut s, a).unwrap();
    let disk = reopen(&path);
    assert_eq!(disk.project.source_graphics[&source], s.project.source_graphics[&source]);
    assert_eq!(disk.project.sequence(second), s.project.sequence(second));
}

#[test]
fn trimming_after_a_watched_still_refresh_saves_only_the_cut() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("photo.png");
    crate::still_migration_tests::oriented_png(&file, 40, 20, 1);
    let (path, mut s, rushes, cuts, source, seq) = folder_with_cut(dir.path(), &file);
    s.execute("media.refreshChanged", json!({})).unwrap();
    crate::still_migration_tests::oriented_png(&file, 60, 20, 1);
    let stamp = std::time::SystemTime::now() + std::time::Duration::from_secs(10);
    std::fs::File::options().write(true).open(&file).unwrap().set_modified(stamp).unwrap();
    assert_eq!(s.execute("media.refreshChanged", json!({})).unwrap()["refreshed"], json!([source]));
    let clip = s.project.sequence(seq).unwrap().video_tracks[0].items[0].id;
    s.execute("timeline.trim", json!({"clip":clip,"edge":"out","deltaFrames":-1})).unwrap();
    assert_eq!(s.execute("project.binStatus", json!({})).unwrap()["dirtyBins"], json!([cuts]));
    save_bin(&mut s, cuts).unwrap();
    assert!(!s.is_dirty());
    assert_eq!(save_bin(&mut s, rushes).unwrap()["bytes"], 0);
    let mut disk = reopen(&path);
    assert_eq!(disk.project.sequence(seq), s.project.sequence(seq));
    disk.execute("media.refreshChanged", json!({})).unwrap();
    assert_eq!(disk.project.item(source).unwrap().as_media().unwrap().info.video.as_ref().unwrap().width, 60);
}

#[test]
fn saving_a_reverted_rename_clears_the_dirty_flag_without_writing() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = Session::default();
    let a = bin(&mut s, "A");
    let (path, mut s) = to_folder(&mut s, dir.path());
    let before = std::fs::read(&path).unwrap();
    for name in ["B", "A"] {
        s.execute("project.renameBin", json!({"bin": a, "name": name})).unwrap();
    }
    assert_eq!(save_bin(&mut s, a).unwrap()["bytes"], 0);
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert!(!s.is_dirty());
    s.execute("edit.undo", json!({})).unwrap();
    assert!(s.is_dirty());
}

#[test]
fn undo_keeps_watched_dimensions_and_only_redoes_the_edit() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("photo.png");
    crate::still_migration_tests::oriented_png(&file, 40, 20, 1);
    let (path, mut s, _, cuts, source, _) = folder_with_cut(dir.path(), &file);
    s.execute("media.refreshChanged", json!({})).unwrap();
    s.execute("project.renameBin", json!({"bin": cuts, "name": "Updated"})).unwrap();
    crate::still_migration_tests::oriented_png(&file, 60, 20, 1);
    let stamp = std::time::SystemTime::now() + std::time::Duration::from_secs(10);
    std::fs::File::options().write(true).open(&file).unwrap().set_modified(stamp).unwrap();
    assert_eq!(s.execute("media.refreshChanged", json!({})).unwrap()["refreshed"], json!([source]));
    let refreshed = s.project.item(source).unwrap().clone();
    assert_eq!(refreshed.as_media().unwrap().info.video.as_ref().unwrap().width, 60);
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(s.project.item(source), Some(&refreshed));
    assert!(!s.is_dirty());
    s.execute("edit.redo", json!({})).unwrap();
    assert_eq!(s.project.item(source), Some(&refreshed));
    assert_eq!(s.execute("project.binStatus", json!({})).unwrap()["dirtyBins"], json!([cuts]));
    save_bin(&mut s, cuts).unwrap();
    assert!(!s.is_dirty());
    assert_eq!(reopen(&path).project.root, s.project.root);
}

#[test]
fn undo_relink_does_not_apply_a_watched_replacement_to_the_original() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("original.png");
    let other = dir.path().join("replacement.png");
    crate::still_migration_tests::oriented_png(&file, 40, 20, 1);
    crate::still_migration_tests::oriented_png(&other, 50, 20, 1);
    let (_, mut s, _, _, source, _) = folder_with_cut(dir.path(), &file);
    s.execute("media.refreshChanged", json!({})).unwrap();
    let original = s.project.item(source).unwrap().clone();
    s.execute("media.relink", json!({"item":source,"path":other,"force":true,"relinkOthers":false})).unwrap();
    s.execute("media.refreshChanged", json!({})).unwrap();
    crate::still_migration_tests::oriented_png(&other, 60, 20, 1);
    let stamp = std::time::SystemTime::now() + std::time::Duration::from_secs(10);
    std::fs::File::options().write(true).open(&other).unwrap().set_modified(stamp).unwrap();
    assert_eq!(s.execute("media.refreshChanged", json!({})).unwrap()["refreshed"], json!([source]));
    s.execute("file.save", json!({})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(s.project.item(source), Some(&original));
    assert!(s.is_dirty());
    s.execute("edit.redo", json!({})).unwrap();
    assert_eq!(s.project.item(source).unwrap().as_media().unwrap().info.video.as_ref().unwrap().width, 60);
    assert!(!s.is_dirty());
}
