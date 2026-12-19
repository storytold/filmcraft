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
fn premiere_projects_are_read_not_written() {
    assert!(!Format::ALL.contains(&Format::Prproj), "export menus list Format::ALL");
    let mut p = Project::new("p");
    let s = sequence(&mut p, "S", FrameRate::FPS_25, false);
    assert!(export(&p, s, Format::Prproj, &ExportOptions::default()).is_err());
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
fn review_unused_saved_palette_warns_for_lossy_exports() {
    let mut project = Project::new("Palette only");
    let seq = sequence(&mut project, "Sequence", FrameRate::FPS_25, false);
    project.custom_colors.push(filmcraft_project::HexColor([18, 52, 86]));
    project.custom_color_names.insert(project.custom_colors[0], "Review".into());
    for format in [Format::Edl, Format::Fcp7Xml, Format::Fcpxml, Format::Aaf, Format::Omf] {
        let (_, report) = export(&project, seq, format, &ExportOptions::default()).unwrap();
        assert!(report.mentions("palette"), "{format:?}: {report}");
    }
    let (_, report) = export(&project, seq, Format::Otio, &ExportOptions::default()).unwrap();
    assert!(!report.mentions("palette"), "OTIO preserves the palette: {report}");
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

/// #4477: Cross Dissolve's Mix through interchange. OTIO keeps the whole instance, so a dissolve
/// saved before #4477 (no Mix: Straight) and a new one (Eased) come back as they were. The formats
/// that carry a transition by its name only (EDL, FCP7 XML, FCPXML, AAF, OMF) read it back as a new
/// instance, Eased: their export warns when that changes a Straight dissolve, and only then.
#[test]
fn cross_dissolve_mix_through_interchange() {
    use filmcraft_project::vtransition::cross_dissolve_eased;
    let r = FrameRate::FPS_25;
    let mut p = Project::new("mix");
    let a = media(&mut p, "/m/a.mov", true, false, r);
    let s = sequence(&mut p, "S", r, false);
    let v1 = clip(&mut p, s, TrackKind::Video, 0, a, 0..50, 0);
    let v2 = clip(&mut p, s, TrackKind::Video, 0, a, 50..100, 100);
    let v3 = clip(&mut p, s, TrackKind::Video, 0, a, 100..150, 200);
    transition(&mut p, s, (TrackKind::Video, 0), "cross_dissolve", (Some(v1), Some(v2)), 45..55, TransitionAlign::CenterAtCut);
    transition(&mut p, s, (TrackKind::Video, 0), "cross_dissolve", (Some(v2), Some(v3)), 95..105, TransitionAlign::CenterAtCut);
    // the first one as a project saved before #4477 holds it: no parameters at all
    p.sequence_mut(s).unwrap().video_tracks[0].transitions[0].effect.params.clear();
    let mixes = |p: &Project, s| p.sequence(s).unwrap().video_tracks[0].transitions.iter().map(|t| cross_dissolve_eased(&t.effect)).collect::<Vec<_>>();
    assert_eq!(mixes(&p, s), [false, true]);
    let warning = "Mix Straight (Linear Light)";

    let (bytes, rep) = export(&p, s, Format::Otio, &ExportOptions::default()).unwrap();
    assert!(!rep.mentions(warning), "{rep}");
    let (back, _) = import(&bytes, Format::Otio, None).unwrap();
    let bs = back.project.sequence(back.sequences[0]).unwrap();
    let effects: Vec<_> = bs.video_tracks[0].transitions.iter().map(|t| &t.effect).collect();
    let before: Vec<_> = p.sequence(s).unwrap().video_tracks[0].transitions.iter().map(|t| &t.effect).collect();
    assert_eq!(effects, before, "OTIO keeps both instances as they are");

    for format in [Format::Fcp7Xml, Format::Fcpxml, Format::Edl] {
        let (bytes, rep) = export(&p, s, format, &ExportOptions::default()).unwrap();
        assert!(rep.mentions(warning), "{format:?}: {rep}");
        let (back, _) = import(&bytes, format, None).unwrap();
        let ts = &back.project.sequence(back.sequences[0]).unwrap().video_tracks[0].transitions;
        assert!(!ts.is_empty() && ts.iter().all(|t| t.effect.effect == "cross_dissolve" && cross_dissolve_eased(&t.effect)), "{format:?}: {ts:?}");
    }
    for format in [Format::Aaf, Format::Omf] {
        let (_, rep) = export(&p, s, format, &ExportOptions::default()).unwrap();
        assert!(rep.mentions(warning), "{format:?}: {rep}");
    }
    // nothing to warn about once every dissolve is Eased
    p.sequence_mut(s).unwrap().video_tracks[0].transitions[0].effect = filmcraft_project::find_effect("cross_dissolve").unwrap().instance();
    let (_, rep) = export(&p, s, Format::Fcp7Xml, &ExportOptions::default()).unwrap();
    assert!(!rep.mentions(warning), "{rep}");

    // an OTIO dissolve from another application (no FilmCraft metadata) is a new instance: Eased
    let doc = String::from_utf8(bytes_without_filmcraft_effect(&export(&p, s, Format::Otio, &ExportOptions::default()).unwrap().0)).unwrap();
    let (back, _) = import(doc.as_bytes(), Format::Otio, None).unwrap();
    let ts = &back.project.sequence(back.sequences[0]).unwrap().video_tracks[0].transitions;
    assert!(!ts.is_empty() && ts.iter().all(|t| t.effect.effect == "cross_dissolve" && cross_dissolve_eased(&t.effect)), "{ts:?}");
}

/// An OTIO document with the FilmCraft effect of every transition removed, as another application
/// writes it (name and `transition_type` only).
fn bytes_without_filmcraft_effect(otio: &[u8]) -> Vec<u8> {
    fn strip(v: &mut serde_json::Value) {
        match v {
            serde_json::Value::Object(m) => {
                if m.get("OTIO_SCHEMA").and_then(|s| s.as_str()).is_some_and(|s| s.starts_with("Transition")) {
                    m.insert("metadata".into(), serde_json::json!({}));
                }
                m.values_mut().for_each(strip);
            }
            serde_json::Value::Array(a) => a.iter_mut().for_each(strip),
            _ => {}
        }
    }
    let mut v: serde_json::Value = serde_json::from_slice(otio).unwrap();
    strip(&mut v);
    serde_json::to_vec(&v).unwrap()
}
