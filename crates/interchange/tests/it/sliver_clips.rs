//! An audio clip can be shorter than a frame (its edges can sit between frames). One whose two edges
//! round to the same frame was written to the EDL as an event with no length. The writer now leaves it
//! out and names it in the report.

use crate::support;

use filmcraft_interchange::{ExportOptions, Format, Report, export};
use filmcraft_project::{ItemId, Project, TrackKind};
use filmcraft_time::{FrameRate, Tick};
use support::*;

const RATE: FrameRate = FrameRate::FPS_24;
const SLIVER: &str = "Sliver";

/// V1: a picture clip (frames 0–200) linked to the sliver. A1: a clip (0–150), the sliver a twentieth
/// of a frame after frame 150 and a third of a frame long, and a clip (151–200).
fn project_with_a_sliver() -> (Project, ItemId) {
    let mut p = Project::new("Slivers");
    let s = sequence(&mut p, "Cut", RATE, false);
    let a = media(&mut p, "/m/a.mov", true, true, RATE);
    let picture = clip(&mut p, s, TrackKind::Video, 0, a, 0..200, 0);
    clip(&mut p, s, TrackKind::Audio, 0, a, 0..150, 0);
    let sliver = clip(&mut p, s, TrackKind::Audio, 0, a, 150..151, 150);
    clip(&mut p, s, TrackKind::Audio, 0, a, 151..200, 151);
    link(&mut p, s, &[picture, sliver]);
    let frame = f(RATE, 1);
    let (_, it) = p.sequence_mut(s).unwrap().find_item_mut(sliver).unwrap();
    it.name = SLIVER.into();
    it.start = f(RATE, 150) + Tick(frame.0 / 20);
    it.duration = Tick(frame.0 / 3);
    (p, s)
}

fn names_the_sliver(report: &Report) -> bool {
    report.warnings().any(|e| e.message.contains(&format!("\"{SLIVER}\"")))
}

#[test]
fn edl_leaves_out_a_clip_shorter_than_a_frame_and_names_it() {
    let (p, s) = project_with_a_sliver();
    let (bytes, report) = export(&p, s, Format::Edl, &ExportOptions::default()).expect("export");
    let edl = String::from_utf8(bytes).unwrap();
    let events = edl.lines().filter(|l| l.split_whitespace().next().is_some_and(|n| n.len() == 3 && n.bytes().all(|b| b.is_ascii_digit())));
    for line in events {
        let record: Vec<&str> = line.split_whitespace().rev().take(2).collect();
        assert_ne!(record[0], record[1], "an event with no length: {line}\n{edl}");
    }
    assert!(names_the_sliver(&report), "{report}");
}
