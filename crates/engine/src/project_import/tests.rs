//! Native project files and test footage generated here with FilmCraft's own writer and codecs.

use std::path::Path;
use std::sync::Arc;

use filmcraft_geom::Vec2;
use filmcraft_media::{DemoScene, Generator, MediaSource, generators::GeneratorSource};
use filmcraft_project::{
    Camera, Caption, CaptionTrack, ItemId, ItemKind, Keyframe, Label, MediaClip, MediaRef, MergedClip, MulticamSource, ParamValue, Project, ProjectLut,
    SequenceSettings, SourceGraphic, Track, TrackId, TrackKind, TrackSend, Transcript, Transition, TransitionId, find_effect,
};
use filmcraft_time::{FrameRate, Tick, TimeRange};
use serde_json::{Value, json};

use crate::Session;

fn assert_imported_file(session: &Session, item: ItemId, path: &Path) {
    let media = session.project.item(item).unwrap().as_media().unwrap();
    assert!(matches!(&media.media, MediaRef::File { path: p } if Path::new(p) == path));
    let opened = session.media.full_res_source(&session.project, item, &*session.services).unwrap();
    assert_eq!(opened.info().duration, media.info.duration);
    assert_eq!(opened.info().container, media.info.container);
    assert!(opened.audio(0, 4, 48_000).unwrap().channels[0].iter().any(|sample| *sample > 0.1));
}

fn result_ids(values: &Value) -> Vec<ItemId> {
    values.as_array().unwrap().iter().map(|id| ItemId(id.as_u64().unwrap())).collect()
}

#[test]
fn importing_a_project_keeps_source_relative_media_across_undo_redo_and_reopen() {
    let temp = tempfile::tempdir().unwrap();
    let source_dir = temp.path().join("from");
    let target_dir = temp.path().join("into");
    for (dir, frames) in [(&source_dir, 4_800), (&target_dir, 2_400)] {
        std::fs::create_dir(dir).unwrap();
        std::fs::write(dir.join("dialogue.wav"), filmcraft_media::wav::write_wav16(&vec![0.25; frames], 1, 48_000)).unwrap();
    }
    let source_path = source_dir.join("Source.FCPROJ");
    let target_path = target_dir.join("Destination.fcproj");
    let mut source = Session::default();
    let source_media = source.execute("file.import", json!({"path":source_dir.join("dialogue.wav")})).unwrap();
    let source_media = result_ids(&source_media["items"])[0];
    source.execute("file.newSequence", json!({"name":"Edited Voice"})).unwrap();
    std::fs::copy(source_dir.join("dialogue.wav"), source_dir.join("proxy.wav")).unwrap();
    let removed = source_dir.join("removed.wav");
    std::fs::copy(source_dir.join("dialogue.wav"), &removed).unwrap();
    source.execute("file.import", json!({"path":removed})).unwrap();
    source
        .edit("Set up fixture", |project, _| {
            let media = project.item_mut(source_media).unwrap().as_media_mut().unwrap();
            media.proxy = Some(MediaRef::File { path: source_dir.join("proxy.wav").to_string_lossy().into_owned() });
            Ok(())
        })
        .unwrap();
    source.execute("file.saveAs", json!({"path":source_path})).unwrap();
    let source_bytes = std::fs::read(&source_path).unwrap();
    std::fs::remove_file(&removed).unwrap();
    let saved = filmcraft_format::decode(&source_bytes).unwrap().project;
    assert!(matches!(&saved.item(source_media).unwrap().as_media().unwrap().media, MediaRef::File { path } if path == "dialogue.wav"));

    let mut target = Session::default();
    let target_media = target.execute("file.import", json!({"path":target_dir.join("dialogue.wav")})).unwrap();
    let target_media = result_ids(&target_media["items"])[0];
    assert_eq!(target_media, source_media, "both documents started numbering items at the same id");
    target.execute("file.newSequence", json!({"name":"Destination Cut"})).unwrap();
    target.execute("file.saveAs", json!({"path":target_path})).unwrap();
    let original = target.project.clone();
    let active = target.state.active_sequence;
    let report = target.execute("file.import", json!({"paths":[source_path]})).unwrap();
    let new_media = result_ids(&report["documents"][0]["items"])[0];
    let new_seq = result_ids(&report["sequences"])[0];
    assert_ne!(new_media, target_media);
    assert_eq!(target.project.item(new_seq).unwrap().name, "Edited Voice");
    assert_eq!(target.path.as_deref(), target_path.to_str());
    assert_eq!(target.state.active_sequence, active);
    assert!(target.is_dirty());
    let missing = &report["documents"][0]["missingMedia"][0];
    let missing_id = ItemId(missing["item"].as_u64().unwrap());
    assert_eq!(missing["status"], "missing");
    assert_eq!(missing["fileName"], "removed.wav");
    assert!(target.offline.missing.contains(&missing_id));
    assert_imported_file(&target, new_media, &source_dir.join("dialogue.wav"));
    assert_imported_file(&target, target_media, &target_dir.join("dialogue.wav"));

    target.execute("edit.undo", json!({})).unwrap();
    assert_eq!(*target.project, *original);
    assert!(!target.offline.missing.contains(&missing_id));
    target.execute("edit.redo", json!({})).unwrap();
    assert!(target.offline.missing.contains(&missing_id));
    assert_imported_file(&target, new_media, &source_dir.join("dialogue.wav"));
    target.execute("file.save", json!({})).unwrap();
    target.execute("file.open", json!({"path":target_path})).unwrap();
    assert_imported_file(&target, new_media, &source_dir.join("dialogue.wav"));
    assert_imported_file(&target, target_media, &target_dir.join("dialogue.wav"));
    let proxy = target.project.item(new_media).unwrap().as_media().unwrap().proxy.as_ref().unwrap();
    assert!(matches!(proxy, MediaRef::File { path } if Path::new(path) == source_dir.join("proxy.wav")));
    assert_eq!(std::fs::read(source_path).unwrap(), source_bytes);
}

#[test]
fn importing_a_project_remaps_the_editable_relationships_between_sequences_and_assets() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("cut.fcproj");
    let mut source = Project::new("Source");
    source.notes = "Source notes".into();
    let bin = source.add_bin("Reusable edits", None);
    let rate = FrameRate::FPS_24;
    let span = TimeRange::new(Tick::ZERO, rate.tick_of(24));
    let settings = SequenceSettings { frame_rate: rate, ..Default::default() };
    let inner = source.new_sequence("Multi-camera source", settings.clone(), 1, 1, Some(bin));
    let outer = source.new_sequence("Cut", settings, 1, 0, Some(bin));
    let generated = Generator::Demo(DemoScene::Aurora);
    let info = GeneratorSource::new(generated.clone(), 64, 36, rate, span.duration).info().clone();
    let media = source.add_item(
        "Camera A",
        Label::Iris,
        ItemKind::Media(Box::new(MediaClip {
            media: MediaRef::Generator(generated),
            info,
            interpret: Default::default(),
            mark_in: None,
            mark_out: None,
            markers: vec![],
            offline: false,
            proxy: None,
            proxy_made_from: None,
            identity: None,
            last_read: None,
        })),
        Some(bin),
    );
    source.transcripts.insert(media, Arc::new(Transcript { source: "manual".into(), ..Default::default() }));
    let subclip = source.add_item("Select", Label::Iris, ItemKind::Subclip { parent: media, range: span, restrict_trims: true }, Some(bin));
    for id in [media, subclip] {
        source.item_mut(id).unwrap().metadata.insert(filmcraft_project::FREEFORM_STACK.into(), media.0.to_string());
    }
    let graphic = source.add_item("Lower third", Label::Iris, ItemKind::Graphic { width: 1920, height: 1080, rate }, Some(bin));
    let layer = filmcraft_project::graphic::new_text_layer("Editorial credit", Vec2::new(80.0, 980.0), 40.0);
    source.source_graphics.insert(graphic, SourceGraphic { layers: vec![layer], ..Default::default() });

    let mut v = source.make_track_item(subclip, TrackKind::Video, Tick::ZERO, span, rate).unwrap();
    let mut a = source.make_track_item(media, TrackKind::Audio, Tick::ZERO, span, rate).unwrap();
    v.link = Some(source.alloc_id());
    a.link = v.link;
    v.group = Some(source.alloc_id());
    a.group = v.group;
    let mut captions = CaptionTrack::new(TrackId(source.alloc_id()), "Captions".into(), Default::default());
    captions.captions.push(Caption {
        id: filmcraft_project::ClipId(source.alloc_id()),
        start: Tick::ZERO,
        duration: span.duration,
        text: "A caption".into(),
        speaker: None,
        cue_id: None,
        settings: String::new(),
    });
    let submix = TrackId(source.alloc_id());
    let q = source.sequence_mut(inner).unwrap();
    let camera =
        Camera { name: "A".into(), video_track: Some(q.video_tracks[0].id), audio_tracks: vec![q.audio_tracks[0].id], enabled: true, source: Some(subclip) };
    q.multicam = Some(MulticamSource { cameras: vec![camera], ..Default::default() });
    q.merged = Some(MergedClip { video: Some(subclip), audio: vec![media], ..Default::default() });
    q.video_tracks[0].items.push(v);
    q.audio_tracks[0].items.push(a);
    q.caption_tracks.push(captions);
    q.submix_tracks.push(Track::new(submix, TrackKind::Audio, "Bus".into()));
    q.audio_tracks[0].mixer.output = Some(submix);
    q.audio_tracks[0].mixer.sends.push(TrackSend::new(submix));

    let nested = source.make_track_item(inner, TrackKind::Video, Tick::ZERO, span, rate).unwrap();
    let mut title = source.make_track_item(graphic, TrackKind::Video, span.duration, span, rate).unwrap();
    let mut grade = find_effect("lumetri").unwrap().instance();
    let lut_id = format!("lut{}", source.alloc_id());
    let lut =
        ProjectLut { id: lut_id.clone(), name: "Source grade".into(), source_path: None, format: "cube".into(), text: "LUT_1D_SIZE 2\n0 0 0\n1 1 1\n".into() };
    source.luts.push(lut);
    grade.param_mut("input_lut").unwrap().value = ParamValue::Text(format!("lib:{lut_id}"));
    grade.param_mut("temperature").unwrap().keyframes.push(Keyframe::new(rate.tick_of(4), ParamValue::Float(38.0)));
    let transition = Transition {
        id: TransitionId(source.alloc_id()),
        effect: find_effect("cross_dissolve").unwrap().instance(),
        start: rate.tick_of(22),
        duration: rate.tick_of(4),
        from: Some(nested.id),
        to: Some(title.id),
        align: Default::default(),
        reverse: false,
    };
    title.effects.push(grade);
    let q = source.sequence_mut(outer).unwrap();
    q.video_tracks[0].items.extend([nested, title]);
    q.video_tracks[0].transitions.push(transition);
    std::fs::write(&path, filmcraft_format::encode(&source, false)).unwrap();

    let mut target = Session::default();
    let dest = target.execute("file.newBin", json!({"name":"Imported edits"})).unwrap()["bin"].as_u64().unwrap();
    target
        .edit("Destination data", |project, _| {
            project.notes = "Destination notes".into();
            project.settings.ingest.enabled = true;
            while project.next_id <= source.max_id() {
                project.add_bin("Existing bin", None);
            }
            project.luts.push(ProjectLut { name: "Destination grade".into(), ..source.luts[0].clone() });
            Ok(())
        })
        .unwrap();
    for command in ["file.import", "mediaBrowser.import"] {
        let first = target.project.next_id;
        let result = target.execute(command, json!({"paths":[path],"bin":dest})).unwrap();
        let by_name = |name| result_ids(&result["documents"][0]["items"]).into_iter().find(|&id| target.project.item(id).unwrap().name == name).unwrap();
        let imported_media = by_name("Camera A");
        let imported_subclip = by_name("Select");
        let imported_graphic = by_name("Lower third");
        let imported_inner = by_name("Multi-camera source");
        let imported_outer = by_name("Cut");
        let p = &target.project;
        assert_eq!(p.notes, "Destination notes");
        assert!(p.settings.ingest.enabled);
        let imported_bin = p.root.find_bin(filmcraft_project::BinId(dest)).unwrap().parent_of(imported_outer).unwrap();
        assert_eq!(p.root.find_bin(imported_bin).unwrap().name, "Reusable edits");
        assert!(imported_outer.0 >= first && imported_media.0 >= first);
        assert_eq!(p.resolve_media(imported_subclip).unwrap().0, imported_media);
        assert_eq!(p.transcripts[&imported_media].source, "manual");
        assert_eq!(p.item(imported_subclip).unwrap().metadata[filmcraft_project::FREEFORM_STACK], imported_media.0.to_string());

        let q = p.sequence(imported_inner).unwrap();
        let camera = &q.multicam.as_ref().unwrap().cameras[0];
        assert_eq!(camera.source, Some(imported_subclip));
        assert_eq!(camera.video_track, Some(q.video_tracks[0].id));
        assert_eq!(camera.audio_tracks, [q.audio_tracks[0].id]);
        assert_eq!(q.merged.as_ref().unwrap().audio, [imported_media]);
        let a = &q.audio_tracks[0];
        assert_eq!(q.video_tracks[0].items[0].link, a.items[0].link);
        assert_eq!(q.video_tracks[0].items[0].group, a.items[0].group);
        assert!(a.items[0].link.unwrap() >= first && a.items[0].group.unwrap() >= first);
        assert_eq!(a.mixer.output, Some(q.submix_tracks[0].id));
        assert_eq!(a.mixer.sends[0].target, q.submix_tracks[0].id);
        assert_eq!(q.caption_tracks[0].captions[0].text, "A caption");
        assert!(q.caption_tracks[0].captions[0].id.0 >= first);

        let track = &p.sequence(imported_outer).unwrap().video_tracks[0];
        assert_eq!(track.items[0].item, imported_inner);
        assert!(track.items[0].multicam.unwrap().enabled);
        assert_eq!(track.items[1].item, imported_graphic);
        let text = |e: &filmcraft_project::EffectInstance| e.params.get("text").unwrap().value.clone();
        let layer = track.items[1].effects.iter().find(|e| e.effect == filmcraft_project::graphic::TEXT_LAYER).unwrap();
        assert_eq!(text(&p.source_graphics[&imported_graphic].layers[0]), text(layer));
        let grade = track.items[1].effects.iter().find(|e| e.effect == "lumetri").unwrap();
        assert_eq!(grade.param("input_lut").unwrap().value, ParamValue::Text(format!("lib:{}", p.luts.last().unwrap().id)));
        assert_ne!(p.luts.last().unwrap().id, p.luts[0].id);
        assert_eq!(grade.param("temperature").unwrap().keyframes[0].value, ParamValue::Float(38.0));
        let transition = &track.transitions[0];
        assert_eq!((transition.from, transition.to), (Some(track.items[0].id), Some(track.items[1].id)));
        assert_eq!(transition.duration, rate.tick_of(4));
    }
}

#[test]
fn a_missing_clip_source_never_binds_to_an_unrelated_destination_item() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("deleted-source.fcproj");
    let mut target = Session::default();
    let unrelated = target.execute("file.newSequence", json!({"name":"Unrelated edit"})).unwrap()["sequence"].as_u64().unwrap();
    let mut source = Project::new("Source");
    while source.next_id < unrelated {
        source.add_bin("Earlier bin", None);
    }
    let rate = FrameRate::FPS_24;
    let span = TimeRange::new(Tick::ZERO, rate.tick_of(24));
    let graphic = source.add_item("Old source", Label::Iris, ItemKind::Graphic { width: 1920, height: 1080, rate }, None);
    let seq = source.new_sequence("Clip still on timeline", Default::default(), 1, 0, None);
    let clip = source.make_track_item(graphic, TrackKind::Video, Tick::ZERO, span, rate).unwrap();
    source.sequence_mut(seq).unwrap().video_tracks[0].items.push(clip);
    source.items.remove(&graphic);
    source.root.remove_item(graphic);
    std::fs::write(&path, filmcraft_format::encode(&source, false)).unwrap();

    assert_eq!(graphic, ItemId(unrelated));
    let result = target.execute("file.import", json!({"paths":[path]})).unwrap();
    let seq = result_ids(&result["sequences"])[0];
    let dangling = target.project.sequence(seq).unwrap().video_tracks[0].items[0].item;
    assert_ne!(dangling, graphic);
    assert!(target.project.item(dangling).is_none());
    assert!(dangling.0 < target.project.next_id);
}

#[test]
fn a_project_file_imports_as_a_project_when_image_sequence_import_is_requested() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("Cut.fcproj");
    let mut source = Project::new("Source");
    source.new_sequence("Imported cut", Default::default(), 1, 0, None);
    std::fs::write(&path, filmcraft_format::encode(&source, false)).unwrap();
    let mut target = Session::default();
    let result = target.execute("file.import", json!({"paths":[path], "imageSequence":true})).unwrap();
    assert_eq!(result["errors"], json!([]));
    assert!(result.get("imageSequences").is_none());
    let seq = result_ids(&result["sequences"])[0];
    assert_eq!(target.project.item(seq).unwrap().name, "Imported cut");
}

#[test]
fn an_invalid_native_project_reports_the_file_and_leaves_the_current_project_alone() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("invalid.fcproj");
    let mut future: Value = serde_json::from_slice(&filmcraft_format::encode(&Project::new("Source"), false)).unwrap();
    future["schema_version"] = json!(filmcraft_format::SCHEMA_VERSION + 1);
    std::fs::write(&path, serde_json::to_vec(&future).unwrap()).unwrap();
    let mut target = Session::default();
    target.execute("file.newSequence", json!({"name":"Current sequence"})).unwrap();
    let original = target.project.clone();
    let revision = target.revision;
    let error = target.execute("file.import", json!({"paths":[path]})).unwrap_err().to_string();
    assert!(error.contains("invalid.fcproj") && error.contains("newer version of FilmCraft"), "{error}");
    assert_eq!(*target.project, *original);
    assert_eq!(target.revision, revision);
}

#[test]
fn importing_from_the_media_browser_menu_refreshes_missing_media_on_undo_and_redo() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("MediaBrowser.fcproj");
    let mut source = Project::new("Source");
    source.add_item("Missing", Label::Iris, file_media("missing.wav"), None);
    std::fs::write(&path, filmcraft_format::encode(&source, false)).unwrap();
    let mut target = Session::default();
    let report = target.execute("file.importFromMediaBrowser", json!({"paths":[path]})).unwrap();
    let missing = result_ids(&report["documents"][0]["items"])[0];
    assert!(target.offline.missing.contains(&missing));
    target.execute("edit.undo", json!({})).unwrap();
    assert!(!target.offline.missing.contains(&missing));
    target.execute("edit.redo", json!({})).unwrap();
    assert!(target.offline.missing.contains(&missing));
}

#[test]
fn media_only_commands_leave_the_current_project_alone_when_given_a_project_file() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("Other.fcproj");
    let mut source = Project::new("Source");
    source.new_sequence("Other edit", Default::default(), 1, 0, None);
    std::fs::write(&path, filmcraft_format::encode(&source, false)).unwrap();
    let mut target = Session::default();
    target.execute("file.newSequence", json!({"name":"Current sequence"})).unwrap();
    let original = target.project.clone();
    for (command, params) in [
        ("graphics.newFromFile", json!({"path":path})),
        ("edit.pasteMedia", json!({"paths":[path],"place":false})),
        ("edit.pasteMedia", json!({"paths":[path],"place":true})),
    ] {
        let result = target.execute(command, params);
        assert_eq!(*target.project, *original, "{command} changed the current project");
        assert!(result.unwrap_err().to_string().contains("Other.fcproj"));
    }
}

#[test]
fn importing_a_project_refuses_a_media_path_with_conflicting_provenance() {
    let tmp = tempfile::tempdir().unwrap();
    let project_path = tmp.path().join("Other.fcproj");
    // The destination reference simulates a path supplied by its host. The incoming reference
    // is a document-supplied URL and cannot use the destination's access policy.
    let path = "https://example.invalid/dialogue.wav";
    let mut source = Project::new("Source");
    source.add_item("Other media", Label::Iris, file_media(path), None);
    std::fs::write(&project_path, filmcraft_format::encode(&source, false)).unwrap();
    let mut target = Session::default();
    target.edit("Existing media", |p, _| Ok(p.add_item("Current media", Label::Iris, file_media(path), None))).unwrap();
    let original = target.project.clone();
    let error = target.execute("file.import", json!({"paths":[project_path]})).unwrap_err().to_string();
    assert!(error.contains("different access context"), "{error}");
    assert_eq!(*target.project, *original);
    assert_eq!(target.media.follow(path).as_deref(), Ok(path));
}

fn file_media(path: &str) -> ItemKind {
    ItemKind::Media(Box::new(MediaClip {
        media: MediaRef::File { path: path.into() },
        info: filmcraft_media::MediaInfo {
            name: path.into(),
            kind: filmcraft_media::MediaKind::AudioOnly,
            duration: FrameRate::FPS_24.tick_of(24),
            video: None,
            audio_streams: vec![],
            container: "wav".into(),
            start_timecode: None,
            drop_frame_timecode: false,
            file_size: None,
        },
        interpret: Default::default(),
        mark_in: None,
        mark_out: None,
        markers: vec![],
        offline: false,
        proxy: None,
        proxy_made_from: None,
        identity: None,
        last_read: None,
    }))
}

#[test]
fn a_media_browser_drag_with_a_folder_imports_its_media_without_merging_its_project() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("Other.fcproj");
    let mut source = Project::new("Source");
    source.new_sequence("Other edit", Default::default(), 1, 0, None);
    std::fs::write(&path, filmcraft_format::encode(&source, false)).unwrap();
    std::fs::write(tmp.path().join("clip.wav"), filmcraft_media::wav::write_wav16(&[0.25; 120], 1, 48_000)).unwrap();
    let mut target = Session::default();
    let report = target.execute("mediaBrowser.import", json!({"paths":[tmp.path()],"includeProjects":false})).unwrap();
    let imported = result_ids(&report["items"]);
    assert_eq!(imported.len(), 1);
    assert_eq!(target.project.item(imported[0]).unwrap().name, "clip.wav");
    assert!(target.project.sequences().next().is_none());
}

fn composition_link(path: &str) -> filmcraft_project::project_link::ProjectLink {
    filmcraft_project::project_link::ProjectLink {
        version: 1,
        provider: "effectcraft".into(),
        project_path: path.into(),
        object: "comp-1".into(),
        object_name: "Title".into(),
        revision: "saved-revision".into(),
        cache_generation: 7,
        baked: false,
    }
}

#[test]
fn native_import_preserves_linked_composition_identity_paths_and_history() {
    let temp = tempfile::tempdir().unwrap();
    let source_dir = temp.path().join("source");
    let target_dir = temp.path().join("destination");
    std::fs::create_dir(&source_dir).unwrap();
    std::fs::create_dir(&target_dir).unwrap();
    let source_path = source_dir.join("Source.fcproj");
    let target_path = target_dir.join("Target.fcproj");
    let mut source = Project::new("Source");
    let source_id = source.add_item("Linked title", Label::Iris, file_media("cache.wav"), None);
    let link = composition_link("title.ecproj");
    source.project_links.insert(source_id, link.clone());
    std::fs::write(&source_path, filmcraft_format::encode(&source, false)).unwrap();

    let mut target = Session::default();
    let existing = target.edit("Existing asset", |p, _| Ok(p.add_item("Existing", Label::Iris, file_media("existing.wav"), None))).unwrap();
    assert_eq!(existing, source_id, "source and destination ids intentionally collide");
    target.execute("file.saveAs", json!({"path":target_path})).unwrap();
    let original = target.project.clone();
    let report = target.execute("file.import", json!({"path":source_path})).unwrap();
    let imported = result_ids(&report["documents"][0]["items"])[0];
    assert_ne!(imported, existing);
    assert!(!target.project.project_links.contains_key(&existing));
    let expected =
        filmcraft_project::project_link::ProjectLink { project_path: crate::doc_path::resolve(&link.project_path, Some(&source_path)).unwrap(), ..link };
    assert_eq!(target.project.project_links.get(&imported), Some(&expected));
    assert_eq!(target.media.follow(&expected.project_path).as_deref(), Ok(expected.project_path.as_str()));

    target.execute("edit.undo", json!({})).unwrap();
    assert_eq!(*target.project, *original);
    target.execute("edit.redo", json!({})).unwrap();
    assert_eq!(target.project.project_links.get(&imported), Some(&expected));
    target.execute("file.save", json!({})).unwrap();
    target.execute("file.open", json!({"path":target_path})).unwrap();
    assert_eq!(target.project.project_links.get(&imported), Some(&expected));
    assert_eq!(target.media.follow(&expected.project_path).as_deref(), Ok(expected.project_path.as_str()));
}

#[test]
fn native_import_rejects_a_link_with_conflicting_path_provenance() {
    let temp = tempfile::tempdir().unwrap();
    let source_path = temp.path().join("Source.fcproj");
    let path = "https://example.invalid/title.ecproj";
    let mut source = Project::new("Source");
    let source_id = source.add_item("Linked title", Label::Iris, file_media("cache.wav"), None);
    source.project_links.insert(source_id, composition_link(path));
    std::fs::write(&source_path, filmcraft_format::encode(&source, false)).unwrap();
    let mut target = Session::default();
    target
        .edit("Existing link", |p, _| {
            let id = p.add_item("Existing", Label::Iris, file_media("existing.wav"), None);
            p.project_links.insert(id, composition_link(path));
            Ok(())
        })
        .unwrap();
    let original = target.project.clone();
    let error = target.execute("file.import", json!({"path":source_path})).unwrap_err().to_string();
    assert!(error.contains("different access context"), "{error}");
    assert_eq!(*target.project, *original);
    assert_eq!(target.media.follow(path).as_deref(), Ok(path));
}
