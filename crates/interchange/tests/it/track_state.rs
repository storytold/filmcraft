//! Hidden video tracks and muted audio tracks stay off through an interchange file.

use crate::support;

use filmcraft_interchange::{ExportOptions, Format, import};
use filmcraft_project::{Project, Sequence, TrackKind};
use filmcraft_time::FrameRate;
use support::*;

/// A clip with its sound on V1/A1 and one on V2/A2; A1 is muted and V2 hidden.
fn project() -> (Project, filmcraft_project::ItemId) {
    let mut p = Project::new("tracks");
    let m = media(&mut p, "/m/a.mov", true, true, FrameRate::FPS_25);
    let s = sequence(&mut p, "Edit", FrameRate::FPS_25, false);
    for track in 0..2 {
        let v = clip(&mut p, s, TrackKind::Video, track, m, 0..50, 100);
        let a = clip(&mut p, s, TrackKind::Audio, track, m, 0..50, 100);
        link(&mut p, s, &[v, a]);
    }
    let q = p.sequence_mut(s).unwrap();
    q.audio_tracks[0].muted = true;
    q.video_tracks[1].enabled = false;
    (p, s)
}

fn assert_tracks(q: &Sequence, what: &str) {
    assert_eq!([0, 1].map(|t| q.video_tracks[t].enabled), [true, false], "{what}: video tracks shown");
    assert_eq!([0, 1].map(|t| q.audio_tracks[t].muted), [true, false], "{what}: audio tracks muted");
    assert!(q.all_tracks().flat_map(|t| &t.items).all(|i| i.enabled), "{what}: the clips themselves are on");
}

#[test]
fn muted_and_hidden_tracks_stay_off_in_fcp7_xml_and_otio() {
    let (p, s) = project();
    for format in [Format::Fcp7Xml, Format::Otio] {
        let (imp, text, _) = roundtrip(&p, s, format, &ExportOptions::default());
        assert_tracks(imp.project.sequence(only_seq(&imp)).unwrap(), &format!("{format:?}"));
        // a file from another program has the format's own switch and nothing of ours
        let foreign = text.replace("\"muted\": true", "\"muted\": false").replace("\"muted\":true", "\"muted\":false");
        let (imp, _) = import(foreign.as_bytes(), format, None).unwrap();
        assert_tracks(imp.project.sequence(only_seq(&imp)).unwrap(), &format!("{format:?} from another program"));
    }
}

/// FCPXML has no tracks: what is on one that is off is written as disabled clips.
#[test]
fn clips_of_muted_and_hidden_tracks_are_disabled_in_fcpxml() {
    let (p, s) = project();
    let (imp, text, _) = roundtrip(&p, s, Format::Fcpxml, &ExportOptions::default());
    let q = imp.project.sequence(only_seq(&imp)).unwrap();
    let on = |kind: TrackKind| q.tracks(kind).iter().filter_map(|t| t.items.first()).map(|i| i.enabled).collect::<Vec<_>>();
    assert_eq!(on(TrackKind::Video), [true, false], "{text}");
    assert_eq!(on(TrackKind::Audio), [false, true], "{text}");
}
