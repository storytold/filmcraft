//! Crate API: detection, merging fragments into a project, timecode rebasing.

use crate::support;

use std::collections::HashSet;

use filmcraft_interchange::{ExportOptions, Format, detect, export, import, merge_into, rebase_source_timecode};
use filmcraft_project::{ItemKind, Project, TrackKind, TransitionAlign};
use filmcraft_time::FrameRate;
use support::*;

#[test]
fn detect_by_content_and_extension() {
    assert_eq!(detect(b"<?xml version=\"1.0\"?><xmeml version=\"4\"/>", Some("xml")), Some(Format::Fcp7Xml));
    assert_eq!(detect(b"<?xml version=\"1.0\"?><fcpxml version=\"1.11\"/>", Some("xml")), Some(Format::Fcpxml));
    assert_eq!(detect(b"{\"OTIO_SCHEMA\": \"Timeline.1\"}", None), Some(Format::Otio));
    assert_eq!(detect(b"TITLE: x\n", None), Some(Format::Edl));
    assert_eq!(detect(b"", Some("EDL")), Some(Format::Edl));
    assert_eq!(Format::from_extension(".fcpxml"), Some(Format::Fcpxml));
    // Premiere's gzip under its own name, and nothing else's: a gzip `.xml` is not a project
    assert_eq!(detect(&[0x1f, 0x8b, 8, 0], Some("PRPROJ")), Some(Format::Prproj));
    assert_ne!(detect(&[0x1f, 0x8b, 8, 0], Some("xml")), Some(Format::Prproj));
    assert_ne!(detect(b"<PremiereData/>", None), Some(Format::Prproj));
}

#[test]
fn premiere_projects_are_read_and_written() {
    assert!(Format::ALL.contains(&Format::Prproj), "export menus list Format::ALL");
    let mut p = Project::new("p");
    let s = sequence(&mut p, "S", FrameRate::FPS_25, false);
    let (bytes, _) = export(&p, s, Format::Prproj, &ExportOptions::default()).unwrap();
    assert_eq!(&bytes[..2], &[0x1f, 0x8b], "a .prproj is gzip-compressed XML");
    let (imported, _) = import(&bytes, Format::Prproj, None).unwrap();
    assert_eq!(imported.sequences.len(), 1);
    assert_eq!(imported.project.item(imported.sequences[0]).unwrap().name, "S");
}

#[test]
fn merge_reallocates_ids_and_keeps_links() {
    let r = FrameRate::FPS_25;
    let mut src = Project::new("src");
    let a = media(&mut src, "/m/a.mov", true, true, r);
    let s = sequence(&mut src, "S", r, false);
    let v1 = clip(&mut src, s, TrackKind::Video, 0, a, 0..50, 0);
    let a1 = clip(&mut src, s, TrackKind::Audio, 0, a, 0..50, 0);
    link(&mut src, s, &[v1, a1]);
    let v2 = clip(&mut src, s, TrackKind::Video, 0, a, 50..50 + (50), 100);
    transition(&mut src, s, (TrackKind::Video, 0), "cross_dissolve", (Some(v1), Some(v2)), 45..45 + (10), TransitionAlign::CenterAtCut);
    let (bytes, _) = export(&src, s, Format::Fcp7Xml, &ExportOptions::default()).unwrap();
    let (frag, _) = import(&bytes, Format::Fcp7Xml, None).unwrap();

    let mut target = Project::new("target");
    let existing = media(&mut target, "/other.mov", true, false, r);
    let bin = target.add_bin("Imported", None);
    let seqs = merge_into(&mut target, frag, Some(bin));
    assert_eq!(seqs.len(), 1);
    assert!(target.item(existing).is_some());
    let ns = seqs[0];
    assert_eq!(structure(&target, ns, TrackKind::Video), structure(&src, s, TrackKind::Video));
    assert_eq!(links(&target, ns), links(&src, s));
    assert_eq!(target.root.parent_of(ns), Some(bin));
    // every id is unique and below next_id
    let mut ids = HashSet::new();
    for (id, it) in &target.items {
        assert!(ids.insert(id.0));
        if let ItemKind::Sequence(q) = &it.kind {
            for t in q.all_tracks() {
                assert!(ids.insert(t.id.0));
                for c in &t.items {
                    assert!(ids.insert(c.id.0));
                    assert!(target.item(c.item).is_some());
                }
                for x in &t.transitions {
                    assert!(ids.insert(x.id.0));
                    assert!(x.from.is_none_or(|f| t.item(f).is_some()));
                    assert!(x.to.is_none_or(|f| t.item(f).is_some()));
                }
            }
        }
    }
    assert!(ids.iter().all(|i| *i < target.next_id));
}

#[test]
fn otio_import_merges_saved_palette_without_duplicates_or_overflow() {
    use filmcraft_project::HexColor;
    let mut src = Project::new("source");
    src.custom_colors = vec![HexColor([1, 2, 3]), HexColor([4, 5, 6]), HexColor([4, 5, 6])];
    src.custom_color_names.insert(HexColor([4, 5, 6]), "Review".into());
    let seq = sequence(&mut src, "Sequence", FrameRate::FPS_25, false);
    let (bytes, _) = export(&src, seq, Format::Otio, &ExportOptions::default()).unwrap();
    let mut target = Project::new("target");
    target.custom_colors = vec![HexColor([1, 2, 3])];
    let (fragment, _) = import(&bytes, Format::Otio, None).unwrap();
    merge_into(&mut target, fragment, None);
    assert_eq!(target.custom_colors, vec![HexColor([1, 2, 3]), HexColor([4, 5, 6])]);
    assert_eq!(target.custom_color_names[&HexColor([4, 5, 6])], "Review");

    target.custom_colors = (0..63).map(|v| HexColor([v, 0, 0])).collect();
    let (fragment, _) = import(&bytes, Format::Otio, None).unwrap();
    merge_into(&mut target, fragment, None);
    assert_eq!(target.custom_colors.len(), 64);
    assert_eq!(target.custom_colors.last(), Some(&HexColor([1, 2, 3])));
}

#[test]
fn every_export_format_preserves_the_saved_palette() {
    let mut project = Project::new("Palette only");
    let seq = sequence(&mut project, "Sequence", FrameRate::FPS_25, false);
    project.custom_colors.push(filmcraft_project::HexColor([18, 52, 86]));
    project.custom_color_names.insert(project.custom_colors[0], "Review".into());
    for format in Format::ALL {
        let (_, report) = export(&project, seq, format, &ExportOptions::default()).unwrap();
        assert!(!report.mentions("palette"), "{format:?} preserves the palette: {report}");
    }
}

#[test]
fn filmcraft_extensions_survive_aaf_and_omf_conversions() {
    use filmcraft_project::{HexColor, Label, Marker, MarkerId, MarkerKind};

    let r = FrameRate::FPS_24;
    let mut p = Project::new("Extensions");
    let item = media(&mut p, "/m/a.mov", true, true, r);
    let s = sequence(&mut p, "Cut", r, false);
    let v1 = clip(&mut p, s, TrackKind::Video, 0, item, 0..48, 0);
    let v2 = clip(&mut p, s, TrackKind::Video, 0, item, 48..96, 100);
    transition(&mut p, s, (TrackKind::Video, 0), "cross_dissolve", (Some(v1), Some(v2)), 40..56, TransitionAlign::CenterAtCut);
    let a1 = clip(&mut p, s, TrackKind::Audio, 0, item, 0..48, 0);
    let _ = clip(&mut p, s, TrackKind::Audio, 0, item, 48..96, 100);
    let marker_id = MarkerId(p.alloc_id());
    {
        let q = p.sequence_mut(s).unwrap();
        q.video_tracks[0].transitions[0].progress_start = 25.0;
        q.video_tracks[0].transitions[0].progress_end = 75.0;
        q.video_tracks[0].muted = true;
        q.video_tracks[0].solo = true;
        q.video_tracks[0].volume_db = -3.0;
        q.video_tracks[0].pan = 18.0;
        q.audio_tracks[0].muted = true;
        q.audio_tracks[0].volume_db = -2.0;
        q.audio_tracks[0].pan = 9.0;
        q.markers.push(Marker {
            url: "https://example.com/marker".into(),
            author: "Reviewer".into(),
            custom_color: Some(HexColor([0x12, 0x34, 0x56])),
            id: marker_id,
            start: r.tick_of(12),
            duration: filmcraft_time::Tick::ZERO,
            name: "chapter".into(),
            comment: "note".into(),
            kind: MarkerKind::Comment,
            color: Label::Green,
            script: None,
        });
        let (_, clip) = q.find_item_mut(v1).unwrap();
        clip.name = "Shot A".into();
        clip.custom_label_color = Some(HexColor([1, 2, 3]));
        let (_, audio) = q.find_item_mut(a1).unwrap();
        audio.name = "Sound A".into();
        audio.custom_label_color = Some(HexColor([2, 3, 4]));
    }
    p.item_mut(s).unwrap().custom_label_color = Some(HexColor([4, 5, 6]));
    p.custom_colors.push(HexColor([10, 11, 12]));
    p.custom_color_names.insert(HexColor([10, 11, 12]), "Palette".into());
    let document = serde_json::json!({"schema": 1, "composition": "aaf omf document"});
    p.sequence_mut(s).unwrap().composition = Some(Box::new(filmcraft_project::SequenceComposition {
        document: document.clone(),
        background: [1, 2, 3, 255],
        duration: filmcraft_time::Tick(254_016_000_000),
        linked: None,
    }));

    let (bytes, report) = export(&p, s, Format::Aaf, &ExportOptions::default()).unwrap();
    assert!(!report.mentions("palette") && !report.mentions("marker authors"), "{report}");
    let (imp, report) = import(&bytes, Format::Aaf, None).unwrap();
    assert!(!report.mentions("palette") && !report.mentions("marker authors"), "{report}");
    let q = imp.project.sequence(only_seq(&imp)).unwrap();
    assert_eq!(q.composition.as_ref().map(|comp| &comp.document), Some(&document), "AAF composition document");
    assert_eq!(imp.project.custom_colors, vec![HexColor([10, 11, 12])], "AAF palette");
    assert_eq!(imp.project.custom_color_names.get(&HexColor([10, 11, 12])).map(String::as_str), Some("Palette"));
    assert_eq!(imp.project.item(only_seq(&imp)).unwrap().custom_label_color, Some(HexColor([4, 5, 6])), "AAF sequence label");
    assert_eq!((q.video_tracks[0].muted, q.video_tracks[0].solo), (true, true), "AAF video gates");
    assert_eq!((q.video_tracks[0].volume_db, q.video_tracks[0].pan), (-3.0, 18.0), "AAF video mix");
    assert_eq!((q.audio_tracks[0].muted, q.audio_tracks[0].volume_db, q.audio_tracks[0].pan), (true, -2.0, 9.0), "AAF audio mix");
    let marker = q.markers.iter().find(|marker| marker.name == "chapter").expect("AAF marker");
    assert_eq!(marker.custom_color, Some(HexColor([0x12, 0x34, 0x56])), "AAF marker color");
    assert_eq!((marker.author.as_str(), marker.url.as_str()), ("Reviewer", "https://example.com/marker"), "AAF marker details");
    assert_eq!(q.video_tracks[0].transitions[0].progress_start, 25.0, "AAF transition start");
    assert_eq!(q.video_tracks[0].transitions[0].progress_end, 75.0, "AAF transition end");
    let clip = q.video_tracks[0].items.iter().find(|clip| clip.name == "Shot A").expect("AAF clip");
    assert_eq!(clip.custom_label_color, Some(HexColor([1, 2, 3])), "AAF clip label");

    let (bytes, report) = export(&p, s, Format::Omf, &ExportOptions::default()).unwrap();
    assert!(!report.mentions("palette") && !report.mentions("marker authors"), "{report}");
    let (imp, report) = import(&bytes, Format::Omf, None).unwrap();
    assert!(!report.mentions("palette") && !report.mentions("marker authors"), "{report}");
    let q = imp.project.sequence(only_seq(&imp)).unwrap();
    assert_eq!(q.composition.as_ref().map(|comp| &comp.document), Some(&document), "OMF composition document");
    assert_eq!(imp.project.custom_colors, vec![HexColor([10, 11, 12])], "OMF palette");
    assert_eq!(imp.project.custom_color_names.get(&HexColor([10, 11, 12])).map(String::as_str), Some("Palette"));
    assert_eq!(imp.project.item(only_seq(&imp)).unwrap().custom_label_color, Some(HexColor([4, 5, 6])), "OMF sequence label");
    assert_eq!((q.audio_tracks[0].muted, q.audio_tracks[0].volume_db, q.audio_tracks[0].pan), (true, -2.0, 9.0), "OMF audio mix");
    let audio = q.audio_tracks[0].items.iter().find(|clip| clip.name == "Sound A").expect("OMF audio clip");
    assert_eq!(audio.custom_label_color, Some(HexColor([2, 3, 4])), "OMF audio clip label");
}

#[test]
fn review_palette_import_fills_missing_names_at_capacity_without_orphans() {
    use filmcraft_project::HexColor;
    let unnamed = HexColor([1, 0, 0]);
    let named = HexColor([2, 0, 0]);
    let excluded = HexColor([255, 255, 255]);
    for count in [3, 64] {
        let mut target = Project::new("target");
        target.custom_colors = (0..count).map(|v| HexColor([v, 0, 0])).collect();
        target.custom_color_names.insert(named, "Keep target name".into());
        let mut fragment = Project::new("fragment");
        // A new color precedes existing colors: hitting the limit must not end name merging.
        fragment.custom_colors = vec![excluded, unnamed, named];
        fragment.custom_color_names.insert(excluded, "New color".into());
        fragment.custom_color_names.insert(unnamed, "Imported name".into());
        fragment.custom_color_names.insert(named, "Do not overwrite".into());
        merge_into(&mut target, filmcraft_interchange::Imported { project: fragment, sequences: vec![] }, None);
        assert_eq!(target.custom_color_names.get(&unnamed).map(String::as_str), Some("Imported name"));
        assert_eq!(target.custom_color_names.get(&named).map(String::as_str), Some("Keep target name"));
        assert_eq!(target.custom_colors.len(), if count == 64 { 64 } else { 4 });
        assert_eq!(target.custom_color_names.contains_key(&excluded), count < 64, "no name may reference a rejected swatch");
    }
}

#[test]
fn rebase_shifts_source_times() {
    let edl = "TITLE: T\nFCM: NON-DROP FRAME\n\n001  CAM      V     C        01:00:10:00 01:00:12:00 01:00:00:00 01:00:02:00\n* FROM CLIP NAME: cam.mov\n* SOURCE FILE: /m/cam.mov\n";
    let (imp, _) = import(edl.as_bytes(), Format::Edl, None).unwrap();
    let mut p = imp.project;
    let s = imp.sequences[0];
    let r = p.sequence(s).unwrap().settings.frame_rate;
    let item = p.sequence(s).unwrap().video_tracks[0].items[0].item;
    rebase_source_timecode(&mut p, item, 3600 * r.timecode_base(), r);
    assert_eq!(p.sequence(s).unwrap().video_tracks[0].items[0].source_in, r.tick_of(10 * r.timecode_base()));
    assert_eq!(p.item(item).unwrap().as_media().unwrap().info.start_timecode, Some(3600 * r.timecode_base()));
}
#[test]
fn filmcraft_extensions_survive_lossy_interchange_conversions() {
    use filmcraft_project::{HexColor, Label, Marker, MarkerId, MarkerKind, Mask, MaskPath, Param, ParamValue};

    let r = FrameRate::FPS_24;
    let mut p = Project::new("Extensions");
    let item = media(&mut p, "/m/a.mov", true, false, r);
    let s = sequence(&mut p, "Cut", r, false);
    let v1 = clip(&mut p, s, TrackKind::Video, 0, item, 0..48, 0);
    let v2 = clip(&mut p, s, TrackKind::Video, 0, item, 48..96, 100);
    transition(&mut p, s, (TrackKind::Video, 0), "cross_dissolve", (Some(v1), Some(v2)), 40..56, TransitionAlign::CenterAtCut);
    let marker_id = MarkerId(p.alloc_id());
    {
        let q = p.sequence_mut(s).unwrap();
        q.video_tracks[0].transitions[0].progress_start = 25.0;
        q.video_tracks[0].transitions[0].progress_end = 75.0;
        q.video_tracks[0].muted = true;
        q.video_tracks[0].solo = true;
        q.video_tracks[0].volume_db = -3.0;
        q.video_tracks[0].pan = 18.0;
        q.markers.push(Marker {
            url: "https://example.com/marker".into(),
            author: "Reviewer".into(),
            custom_color: Some(HexColor([0x12, 0x34, 0x56])),
            id: marker_id,
            start: r.tick_of(12),
            duration: filmcraft_time::Tick::ZERO,
            name: "chapter".into(),
            comment: "note".into(),
            kind: MarkerKind::Comment,
            color: Label::Green,
            script: None,
        });
        let (_, clip) = q.find_item_mut(v1).unwrap();
        clip.name = "Shot A".into();
        clip.custom_label_color = Some(HexColor([1, 2, 3]));
        let opacity = clip.effects.iter_mut().find(|effect| effect.effect == "opacity").unwrap();
        opacity.masks.push(Mask::new("Mask (1)", MaskPath::rect(1.0, 2.0, 30.0, 20.0)));
        let mut text = Param::new(ParamValue::Text("Hi".into()));
        text.text_interpolation = filmcraft_project::keyframe::TextInterpolation::Characters;
        opacity.params.insert("text".into(), text);
    }
    p.item_mut(s).unwrap().custom_label_color = Some(HexColor([4, 5, 6]));
    p.custom_colors.push(HexColor([10, 11, 12]));
    p.custom_color_names.insert(HexColor([10, 11, 12]), "Palette".into());
    let document = serde_json::json!({"schema": 1, "composition": "embedded document"});
    p.sequence_mut(s).unwrap().composition = Some(Box::new(filmcraft_project::SequenceComposition {
        document: document.clone(),
        background: [4, 8, 12, 255],
        duration: filmcraft_time::Tick(254_016_000_000),
        linked: None,
    }));

    for format in [Format::Fcp7Xml, Format::Fcpxml, Format::Prproj, Format::Edl] {
        let (bytes, report) = export(&p, s, format, &ExportOptions::default()).unwrap();
        let report_text = report.to_string();
        assert!(
            !report_text.contains("palette") && !report_text.contains("marker authors") && !report_text.contains("custom label"),
            "{format:?}: {report_text}"
        );
        let base_dir = (format == Format::Prproj).then_some("/");
        let (imp, report) = import(&bytes, format, base_dir).unwrap();
        assert!(!report.to_string().contains("palette"), "{format:?}: {report}");
        let q = imp.project.sequence(only_seq(&imp)).unwrap();
        let composition = q.composition.as_ref().unwrap_or_else(|| panic!("{format:?}: composition document missing"));
        assert_eq!(composition.document, document, "{format:?}: composition document");
        assert_eq!(
            (composition.background, composition.duration),
            ([4, 8, 12, 255], filmcraft_time::Tick(254_016_000_000)),
            "{format:?}: composition settings"
        );
        assert_eq!(
            (q.video_tracks[0].transitions[0].progress_start, q.video_tracks[0].transitions[0].progress_end),
            (25.0, 75.0),
            "{format:?}: transition Start/End"
        );
        assert_eq!(imp.project.custom_colors, vec![HexColor([10, 11, 12])], "{format:?}: palette");
        assert_eq!(imp.project.custom_color_names.get(&HexColor([10, 11, 12])).map(String::as_str), Some("Palette"));
        assert_eq!(imp.project.item(only_seq(&imp)).unwrap().custom_label_color, Some(HexColor([4, 5, 6])), "{format:?}: sequence label");
        assert_eq!((q.video_tracks[0].muted, q.video_tracks[0].solo), (true, true), "{format:?}: track gates");
        assert_eq!((q.video_tracks[0].volume_db, q.video_tracks[0].pan), (-3.0, 18.0), "{format:?}: track mix");
        let marker = q.markers.iter().find(|marker| marker.name == "chapter").unwrap_or_else(|| panic!("{format:?}: marker missing"));
        assert_eq!(marker.custom_color, Some(HexColor([0x12, 0x34, 0x56])), "{format:?}: marker color");
        assert_eq!((marker.author.as_str(), marker.url.as_str()), ("Reviewer", "https://example.com/marker"), "{format:?}: marker details");
        let clip = q.video_tracks[0].items.iter().find(|clip| clip.name == "Shot A").unwrap_or_else(|| panic!("{format:?}: clip missing"));
        assert_eq!(clip.custom_label_color, Some(HexColor([1, 2, 3])), "{format:?}: clip label");
        if format != Format::Edl {
            let opacity = clip.effects.iter().find(|effect| effect.effect == "opacity").expect("opacity effect");
            assert_eq!(opacity.masks.len(), 1, "{format:?}: opacity mask");
            assert_eq!(opacity.masks[0].path.value, ParamValue::Path(MaskPath::rect(1.0, 2.0, 30.0, 20.0)));
        }
    }
}
