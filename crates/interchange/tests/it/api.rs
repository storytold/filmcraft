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

/// #6468: EDL, FCP7 XML, AAF and OMF name an Exponential Fade without its curve, and one read back
/// gets the current curve. Exporting a fade saved with the earlier curve warns once per saved fade;
/// a new fade doesn't, and neither does FCPXML, which writes no audio transitions.
#[test]
fn exporting_a_saved_exponential_fade_warns() {
    let warnings = |format: Format, saved: bool| {
        let r = FrameRate::FPS_25;
        let mut p = Project::new("Fades");
        let m = media(&mut p, "/m/music.wav", false, true, r);
        let s = sequence(&mut p, "Main", r, false);
        let a = clip(&mut p, s, TrackKind::Audio, 0, m, 0..50, 0);
        let b = clip(&mut p, s, TrackKind::Audio, 0, m, 50..100, 100);
        transition(&mut p, s, (TrackKind::Audio, 0), "exponential_fade", (Some(a), Some(b)), 40..60, TransitionAlign::CenterAtCut);
        if saved {
            p.sequence_mut(s).unwrap().audio_tracks[0].transitions[0].effect.params.remove("reference_fade");
        }
        let (_, report) = export(&p, s, format, &ExportOptions::default()).unwrap();
        report.warnings().filter(|w| w.message.contains("Exponential Fade")).map(|w| w.count).sum::<u32>()
    };
    for format in [Format::Edl, Format::Fcp7Xml, Format::Aaf, Format::Omf] {
        assert_eq!(warnings(format, false), 0, "{format:?}: a new fade keeps its curve");
        assert_eq!(warnings(format, true), 1, "{format:?}: a saved fade warns once");
    }
    assert_eq!(warnings(Format::Fcpxml, true), 0, "FCPXML writes no audio transition to warn about");
}

/// #6468, #6353, #6357: import sets the current flags in nested sequences too, so an export that
/// writes a nested sequence must warn for the saved transitions in it, once each, however many
/// clips use it, and not for a sequence no clip reaches. FCP7 XML and AAF write every track of a
/// nested sequence, FCPXML its V1; an EDL holds a nested sequence as one source and OMF its
/// rendered sound, so neither writes the transitions inside it.
#[test]
fn exporting_a_saved_transition_in_a_nested_sequence_warns_once() {
    let r = FrameRate::FPS_25;
    // `inner_uses`: how many clips of Main use Inner. Returns (fade, bars, brighter) warning counts.
    let counts = |format: Format, via_main: bool, inner_uses: usize| {
        let mut p = Project::new("Nested");
        let m = media(&mut p, "/m/take.mov", true, true, r);
        let build = |p: &mut Project, name: &str| {
            let s = sequence(p, name, r, false);
            let a = clip(p, s, TrackKind::Audio, 0, m, 0..60, 0);
            let b = clip(p, s, TrackKind::Audio, 0, m, 60..120, 100);
            transition(p, s, (TrackKind::Audio, 0), "exponential_fade", (Some(a), Some(b)), 50..70, TransitionAlign::CenterAtCut);
            let v = clip(p, s, TrackKind::Video, 0, m, 0..40, 0);
            let w = clip(p, s, TrackKind::Video, 0, m, 40..80, 100);
            let x = clip(p, s, TrackKind::Video, 0, m, 80..120, 200);
            transition(p, s, (TrackKind::Video, 0), "iris_cross", (Some(v), Some(w)), 30..50, TransitionAlign::CenterAtCut);
            transition(p, s, (TrackKind::Video, 0), "non_additive_dissolve", (Some(w), Some(x)), 70..90, TransitionAlign::CenterAtCut);
            // saved before the flags: the older save has none of them
            let q = p.sequence_mut(s).unwrap();
            for t in q.video_tracks[0].transitions.iter_mut().chain(&mut q.audio_tracks[0].transitions) {
                for flag in ["reference_fade", "reference_bars", "reference_brighter"] {
                    t.effect.params.remove(flag);
                }
            }
            s
        };
        let inner = build(&mut p, "Inner");
        // a sequence in a bin that nothing reaches
        build(&mut p, "Orphan");
        let main = sequence(&mut p, "Main", r, false);
        for i in 0..inner_uses as i64 {
            clip(&mut p, main, TrackKind::Video, 0, inner, 120 * i..120 * (i + 1), 0);
            clip(&mut p, main, TrackKind::Audio, 0, inner, 120 * i..120 * (i + 1), 0);
        }
        let root = if via_main { main } else { inner };
        let (_, report) = export(&p, root, format, &ExportOptions::default()).unwrap();
        let n = |what: &str| report.warnings().filter(|w| w.message.contains(what)).map(|w| w.count).sum::<u32>();
        (n("Exponential Fade"), n("Iris Cross"), n("Non-Additive Dissolve"))
    };
    for format in [Format::Fcp7Xml, Format::Aaf] {
        assert_eq!(counts(format, false, 1), (1, 1, 1), "{format:?}: direct");
        assert_eq!(counts(format, true, 1), (1, 1, 1), "{format:?}: through Main");
        assert_eq!(counts(format, true, 2), (1, 1, 1), "{format:?}: a child two clips use counts once");
    }
    assert_eq!(counts(Format::Fcpxml, false, 1), (0, 1, 1), "FCPXML: direct");
    assert_eq!(counts(Format::Fcpxml, true, 2), (0, 1, 1), "FCPXML: through Main, once");
    assert_eq!(counts(Format::Edl, true, 1), (0, 0, 0), "an EDL writes a nested sequence as one source");
    assert_eq!(counts(Format::Omf, true, 1), (0, 0, 0), "OMF writes a nested sequence as rendered sound");
}

/// #6468: the XML writers write a nested child at any depth, so the saved-transition warnings follow
/// them: a saved fade and saved video transitions `links` sequences below the exported one are named
/// once, whether that is 16 or 17 levels down. (AAF keeps its own, shorter limit.)
#[test]
fn saved_transitions_deep_in_a_nested_chain_warn_in_the_xml_writers() {
    let r = FrameRate::FPS_25;
    for links in [16usize, 17, 20] {
        let mut p = Project::new("Chain");
        let m = media(&mut p, "/m/take.mov", true, true, r);
        let leaf = sequence(&mut p, "Leaf", r, false);
        let a = clip(&mut p, leaf, TrackKind::Audio, 0, m, 0..60, 0);
        let b = clip(&mut p, leaf, TrackKind::Audio, 0, m, 60..120, 100);
        transition(&mut p, leaf, (TrackKind::Audio, 0), "exponential_fade", (Some(a), Some(b)), 50..70, TransitionAlign::CenterAtCut);
        let v = clip(&mut p, leaf, TrackKind::Video, 0, m, 0..60, 0);
        let w = clip(&mut p, leaf, TrackKind::Video, 0, m, 60..120, 100);
        transition(&mut p, leaf, (TrackKind::Video, 0), "iris_cross", (Some(v), Some(w)), 50..70, TransitionAlign::CenterAtCut);
        let q = p.sequence_mut(leaf).unwrap();
        for t in q.video_tracks[0].transitions.iter_mut().chain(&mut q.audio_tracks[0].transitions) {
            for flag in ["reference_fade", "reference_bars", "reference_brighter"] {
                t.effect.params.remove(flag);
            }
        }
        let mut below = leaf;
        for level in (0..links).rev() {
            let parent = sequence(&mut p, &format!("L{level}"), r, false);
            clip(&mut p, parent, TrackKind::Video, 0, below, 0..120, 0);
            clip(&mut p, parent, TrackKind::Audio, 0, below, 0..120, 0);
            below = parent;
        }
        for (format, fades) in [(Format::Fcp7Xml, 1), (Format::Fcpxml, 0)] {
            let (_, report) = export(&p, below, format, &ExportOptions::default()).unwrap();
            let n = |what: &str| report.warnings().filter(|w| w.message.contains(what)).map(|w| w.count).sum::<u32>();
            assert_eq!((n("Exponential Fade"), n("Iris Cross")), (fades, 1), "{format:?} links {links}: {report}");
        }
    }
}

#[test]
fn aaf_does_not_warn_about_the_shape_of_a_dropped_transition() {
    let r = FrameRate::FPS_25;
    let mut p = Project::new("Dropped");
    let s = sequence(&mut p, "Main", r, false);
    let g = generator(&mut p, "Black", filmcraft_media::Generator::BlackVideo);
    let v = clip(&mut p, s, TrackKind::Video, 0, g, 0..60, 0);
    transition(&mut p, s, (TrackKind::Video, 0), "iris_cross", (None, Some(v)), 0..10, TransitionAlign::StartAtCut);
    p.sequence_mut(s).unwrap().video_tracks[0].transitions[0].effect.params.remove("reference_bars");
    let (_, report) = export(&p, s, Format::Aaf, &ExportOptions::default()).unwrap();
    assert!(report.warnings().any(|w| w.message.contains("transition without an exported clip")));
    assert!(!report.warnings().any(|w| w.message.contains("Iris Cross")));
}

/// #6468: the AAF warnings cover only what the writer writes. Under a video mixdown the writer
/// renders the picture and writes no video transition (root or nested), so Iris Cross and
/// Non-Additive Dissolve don't warn, while the audio Exponential Fade still does.
#[test]
fn aaf_video_mixdown_warns_only_for_the_audio_transitions_it_writes() {
    use filmcraft_interchange::aaf::{self, AafOptions};
    use filmcraft_interchange::essence::{MediaOptions, MixdownVideo};
    use filmcraft_time::Tick;
    let r = FrameRate::FPS_25;
    let counts = |mixdown: bool, nested: bool| {
        let mut p = Project::new("Mix");
        let m = media(&mut p, "/m/take.mov", true, true, r);
        let build = |p: &mut Project, name: &str| {
            let s = sequence(p, name, r, false);
            let a = clip(p, s, TrackKind::Audio, 0, m, 0..60, 0);
            let b = clip(p, s, TrackKind::Audio, 0, m, 60..120, 100);
            transition(p, s, (TrackKind::Audio, 0), "exponential_fade", (Some(a), Some(b)), 50..70, TransitionAlign::CenterAtCut);
            let v = clip(p, s, TrackKind::Video, 0, m, 0..40, 0);
            let w = clip(p, s, TrackKind::Video, 0, m, 40..80, 100);
            let x = clip(p, s, TrackKind::Video, 0, m, 80..120, 200);
            transition(p, s, (TrackKind::Video, 0), "iris_cross", (Some(v), Some(w)), 30..50, TransitionAlign::CenterAtCut);
            transition(p, s, (TrackKind::Video, 0), "non_additive_dissolve", (Some(w), Some(x)), 70..90, TransitionAlign::CenterAtCut);
            let q = p.sequence_mut(s).unwrap();
            for t in q.video_tracks[0].transitions.iter_mut().chain(&mut q.audio_tracks[0].transitions) {
                for flag in ["reference_fade", "reference_bars", "reference_brighter"] {
                    t.effect.params.remove(flag);
                }
            }
            s
        };
        let root = if nested {
            let inner = build(&mut p, "Inner");
            let main = sequence(&mut p, "Main", r, false);
            clip(&mut p, main, TrackKind::Video, 0, inner, 0..120, 0);
            clip(&mut p, main, TrackKind::Audio, 0, inner, 0..120, 0);
            main
        } else {
            build(&mut p, "Main")
        };
        let mixdown_video = mixdown.then(|| MixdownVideo { path: "/m/mix.mov".into(), start: Tick::ZERO, duration: r.tick_of(120), width: 1920, height: 1080 });
        let opts = AafOptions { media: MediaOptions { mixdown_video, ..MediaOptions::default() }, ..AafOptions::default() };
        let (_, report) = aaf::export(&p, root, &opts).unwrap();
        let n = |what: &str| report.warnings().filter(|w| w.message.contains(what)).map(|w| w.count).sum::<u32>();
        (n("Exponential Fade"), n("Iris Cross"), n("Non-Additive Dissolve"))
    };
    for nested in [false, true] {
        assert_eq!(counts(false, nested), (1, 1, 1), "nested {nested}: video transitions are written without a mixdown");
        assert_eq!(counts(true, nested), (1, 0, 0), "nested {nested}: a mixdown writes no video transition, the audio fade stays");
    }
}

/// #6468: the AAF writer writes `comp::MAX_NESTING` levels of sequences (the exported one is the
/// first) and leaves a deeper one as a gap with a warning, so a saved transition warns at the
/// deepest level it writes and not one level further.
#[test]
fn aaf_warns_for_saved_transitions_only_down_to_the_nesting_level_it_writes() {
    use filmcraft_interchange::aaf::{self, AafOptions};
    let r = FrameRate::FPS_25;
    // a chain Level0 > Level1 > ... > Level<depth>, the transition in the last
    let counts = |depth: usize| {
        let mut p = Project::new("Deep");
        let m = media(&mut p, "/m/take.mov", true, true, r);
        let leaf = sequence(&mut p, &format!("Level{depth}"), r, false);
        let v = clip(&mut p, leaf, TrackKind::Video, 0, m, 0..60, 0);
        let w = clip(&mut p, leaf, TrackKind::Video, 0, m, 60..120, 100);
        transition(&mut p, leaf, (TrackKind::Video, 0), "iris_cross", (Some(v), Some(w)), 50..70, TransitionAlign::CenterAtCut);
        p.sequence_mut(leaf).unwrap().video_tracks[0].transitions[0].effect.params.remove("reference_bars");
        let mut inner = leaf;
        for level in (0..depth).rev() {
            let s = sequence(&mut p, &format!("Level{level}"), r, false);
            clip(&mut p, s, TrackKind::Video, 0, inner, 0..120, 0);
            inner = s;
        }
        let (_, report) = aaf::export(&p, inner, &AafOptions::default()).unwrap();
        let iris = report.warnings().filter(|w| w.message.contains("Iris Cross")).map(|w| w.count).sum::<u32>();
        (iris, report.mentions("nested too deeply"))
    };
    assert_eq!(counts(15), (1, false), "the deepest level the writer writes warns");
    assert_eq!(counts(16), (0, true), "one level deeper is a gap, with its own warning, and no transition to warn about");
}

/// #6468: a sequence two clips reach is written once, where the writer first reaches it. Reached
/// first at the nesting limit its leaf is a gap, and the other clip reuses that composition, so the
/// saved transition in the leaf is not written however short the other path is. The warnings
/// follow what was written, in either clip order.
#[test]
fn aaf_saved_transition_warnings_follow_a_shared_sequence_written_once() {
    use filmcraft_interchange::aaf::{self, AafOptions};
    let r = FrameRate::FPS_25;
    let count = |direct_first: bool| {
        let mut p = Project::new("Shared");
        let m = media(&mut p, "/m/take.mov", true, true, r);
        let leaf = sequence(&mut p, "Leaf", r, false);
        let v = clip(&mut p, leaf, TrackKind::Video, 0, m, 0..60, 0);
        let w = clip(&mut p, leaf, TrackKind::Video, 0, m, 60..120, 100);
        transition(&mut p, leaf, (TrackKind::Video, 0), "iris_cross", (Some(v), Some(w)), 50..70, TransitionAlign::CenterAtCut);
        p.sequence_mut(leaf).unwrap().video_tracks[0].transitions[0].effect.params.remove("reference_bars");
        let wrapper = sequence(&mut p, "Wrapper", r, false);
        clip(&mut p, wrapper, TrackKind::Video, 0, leaf, 0..120, 0);
        // the root (1 level) and 14 intermediates open: the wrapper is the 16th level, its leaf the 17th
        let mut deep = wrapper;
        for level in 0..14 {
            let s = sequence(&mut p, &format!("Mid{level}"), r, false);
            clip(&mut p, s, TrackKind::Video, 0, deep, 0..120, 0);
            deep = s;
        }
        let root = sequence(&mut p, "Root", r, false);
        let (first, second) = if direct_first { (wrapper, deep) } else { (deep, wrapper) };
        clip(&mut p, root, TrackKind::Video, 0, first, 0..120, 0);
        clip(&mut p, root, TrackKind::Video, 0, second, 0..120, 120);
        let (bytes, report) = aaf::export(&p, root, &AafOptions::default()).unwrap();
        let warned = report.warnings().filter(|w| w.message.contains("Iris Cross")).map(|w| w.count).sum::<u32>();
        let (back, _, _) = aaf::import(&bytes, &filmcraft_interchange::ImportOptions::default()).unwrap();
        let written = back
            .project
            .sequences()
            .filter_map(|i| match &i.kind {
                filmcraft_project::ItemKind::Sequence(q) => Some(q),
                _ => None,
            })
            .flat_map(|q| q.video_tracks.iter().flat_map(|t| &t.transitions))
            .count() as u32;
        (warned, written, report.mentions("nested too deeply"))
    };
    assert_eq!(count(true), (1, 1, false), "the direct clip writes the leaf; nothing is cut off");
    assert_eq!(count(false), (0, 0, true), "the leaf was cut off at the limit and the shared composition is reused: no transition, no warning");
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
