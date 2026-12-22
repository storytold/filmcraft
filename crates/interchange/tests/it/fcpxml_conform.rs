//! FCPXML `adjust-conform` (#2218): absent means `fit`, so a clip is scaled into the frame before
//! its transform; `none` keeps the native pixels; `fill` is reported and fitted.

use crate::support;

use filmcraft_interchange::{ExportOptions, Format, Report, import};
use filmcraft_media::Generator;
use filmcraft_project::{ItemId, Project, TrackKind};
use filmcraft_time::FrameRate;
use support::*;

fn doc(conform: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<fcpxml version="1.10">
  <resources>
    <format id="r1" frameDuration="1/25s" width="1920" height="1080"/>
    <format id="r2" frameDuration="1/25s" width="3840" height="2160"/>
    <asset id="a1" name="UHD" start="0s" duration="10s" hasVideo="1" format="r2"><media-rep kind="original-media" src="file:///m/uhd.mov"/></asset>
  </resources>
  <library><event name="E"><project name="P">
    <sequence format="r1" tcStart="0s" tcFormat="NDF"><spine>
      <asset-clip ref="a1" name="UHD" offset="0s" duration="2s">{conform}<adjust-transform scale="1.5 1.5"/></asset-clip>
    </spine></sequence>
  </project></event></library>
</fcpxml>"#
    )
}

fn scale_to_frame(conform: &str) -> (bool, Report) {
    let (imp, rep) = import(doc(conform).as_bytes(), Format::Fcpxml, None).unwrap();
    let s = imp.project.sequence(only_seq(&imp)).unwrap();
    (s.tracks(TrackKind::Video)[0].items[0].scale_to_frame, rep)
}

fn warned(rep: &Report) -> bool {
    rep.entries.iter().any(|e| e.message.contains("adjust-conform"))
}

#[test]
fn a_missing_adjust_conform_means_fit() {
    assert!(scale_to_frame("").0);
    assert!(scale_to_frame(r#"<adjust-conform type="fit"/>"#).0);
}

#[test]
fn none_keeps_the_native_pixels() {
    let (fit, rep) = scale_to_frame(r#"<adjust-conform type="none"/>"#);
    assert!(!fit && !warned(&rep));
}

#[test]
fn fill_is_reported_and_fitted() {
    let (fit, rep) = scale_to_frame(r#"<adjust-conform type="fill"/>"#);
    assert!(fit && warned(&rep));
}

#[test]
fn export_writes_none_for_clips_that_are_not_fitted_and_round_trips() {
    let mut p = Project::new("t");
    let r = FrameRate::FPS_25;
    let a = media(&mut p, "/media/A.mov", true, false, r);
    let s = sequence(&mut p, "Seq", r, false);
    clip(&mut p, s, TrackKind::Video, 0, a, 0..50, 0);
    clip(&mut p, s, TrackKind::Video, 0, a, 50..100, 0);
    p.sequence_mut(s).unwrap().tracks_mut(TrackKind::Video)[0].items[1].scale_to_frame = true;
    let (imp, text, _) = roundtrip(&p, s, Format::Fcpxml, &ExportOptions::default());
    assert_eq!(text.matches(r#"<adjust-conform type="none"/>"#).count(), 1, "{text}");
    let items = &imp.project.sequence(only_seq(&imp)).unwrap().tracks(TrackKind::Video)[0].items;
    assert_eq!((items[0].scale_to_frame, items[1].scale_to_frame), (false, true));
}

/// The clips of each video track that has some, by name, with their flag.
fn flags(p: &Project, s: ItemId) -> Vec<Vec<(String, bool)>> {
    let tracks = p.sequence(s).unwrap().video_tracks.iter().filter(|t| !t.items.is_empty());
    tracks.map(|t| t.items.iter().map(|i| (i.name.clone(), i.scale_to_frame)).collect()).collect()
}

#[test]
fn a_conform_goes_to_its_own_clip_past_stills_generators_and_compound_clips() {
    let d = doc("")
        .replace(
            "</resources>",
            r#"<asset id="a2" name="Still" start="0s" hasVideo="1" format="r2"><media-rep kind="original-media" src="file:///m/still.png"/></asset>
    <effect id="e1" name="Custom" uid=".../Custom.motn"/>
    <media id="m1" name="Compound"><sequence format="r1"><spine>
      <asset-clip ref="a1" name="Inside" offset="0s" duration="2s"><adjust-conform type="none"/></asset-clip>
    </spine></sequence></media>
  </resources>"#,
        )
        .replace(
            "</spine></sequence>\n  </project>",
            r#"<video ref="e1" name="Colour" offset="2s" start="3600s" duration="2s">
        <video ref="e1" name="Shapes" lane="1" offset="3600s" duration="1s"/>
        <asset-clip ref="a1" name="Above" lane="1" offset="7202/2s" duration="1s"><adjust-conform type="none"/></asset-clip>
      </video>
      <video ref="a2" name="Still" offset="4s" duration="2s"/>
      <asset-clip ref="a1" name="Native" offset="6s" duration="2s"><adjust-conform type="none"/></asset-clip>
      <ref-clip ref="m1" name="Compound" offset="8s" duration="2s"/>
    </spine></sequence>
  </project>"#,
        );
    assert!(d.contains("Colour") && d.contains("Inside"), "fixture replace did not apply");
    let (imp, _) = import(d.as_bytes(), Format::Fcpxml, None).unwrap();
    let want = |clips: &[(&str, bool)]| clips.iter().map(|(n, fit)| (n.to_string(), *fit)).collect::<Vec<_>>();
    let v1 = want(&[("UHD", true), ("Still", true), ("Native", false), ("Compound", true)]);
    assert_eq!(flags(&imp.project, only_seq(&imp)), [v1, want(&[("Above", false)])]);
}

#[test]
fn a_round_trip_keeps_each_flag_past_a_generator_and_a_nested_sequence() {
    let mut p = Project::new("t");
    let r = FrameRate::FPS_25;
    let a = media(&mut p, "/media/A.mov", true, false, r);
    let matte = generator(&mut p, "Matte", Generator::BlackVideo);
    let nest = sequence(&mut p, "Nest", r, false);
    clip(&mut p, nest, TrackKind::Video, 0, a, 0..50, 0);
    let s = sequence(&mut p, "Seq", r, false);
    for (track, item, frames, fit) in
        [(0, matte, 0..50, false), (0, a, 50..100, true), (0, nest, 100..150, false), (1, matte, 0..60, true), (1, a, 60..100, false)]
    {
        let c = clip(&mut p, s, TrackKind::Video, track, item, frames, 0);
        p.sequence_mut(s).unwrap().find_item_mut(c).unwrap().1.scale_to_frame = fit;
    }
    let (imp, text, _) = roundtrip(&p, s, Format::Fcpxml, &ExportOptions::default());
    let mut want = flags(&p, s);
    // a generator is written as a gap
    want.iter_mut().for_each(|t| t.retain(|(name, _)| name != "Matte"));
    assert_eq!(flags(&imp.project, only_seq(&imp)), want, "{text}");
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(48))]
    /// Whatever mix of fitted and native-size clips on any video track, a round trip keeps each flag.
    #[test]
    fn scale_to_frame_survives_a_round_trip(flags in proptest::collection::vec((0usize..3, proptest::bool::ANY), 1..20)) {
        let mut p = Project::new("t");
        let r = FrameRate::FPS_25;
        let a = media(&mut p, "/media/A.mov", true, false, r);
        let s = sequence(&mut p, "Seq", r, false);
        let mut ends = [0i64; 3];
        for (track, fit) in &flags {
            let c = clip(&mut p, s, TrackKind::Video, *track, a, ends[*track]..ends[*track] + 10, 0);
            ends[*track] += 10;
            p.sequence_mut(s).unwrap().find_item_mut(c).unwrap().1.scale_to_frame = *fit;
        }
        let want = |p: &Project, s| -> Vec<Vec<bool>> {
            p.sequence(s).unwrap().tracks(TrackKind::Video).iter().map(|t| t.items.iter().map(|i| i.scale_to_frame).collect()).collect()
        };
        let (imp, text, _) = roundtrip(&p, s, Format::Fcpxml, &ExportOptions::default());
        let got = want(&imp.project, only_seq(&imp));
        let mut exp = want(&p, s);
        exp.retain(|t| !t.is_empty());
        let mut got_t = got;
        got_t.retain(|t| !t.is_empty());
        proptest::prop_assert_eq!(got_t, exp, "{}", text);
    }
}

#[test]
fn a_conform_on_the_inner_video_of_a_clip_is_honoured() {
    let d = doc("").replace(
        r#"<asset-clip ref="a1" name="UHD" offset="0s" duration="2s"><adjust-transform scale="1.5 1.5"/></asset-clip>"#,
        r#"<clip name="UHD" offset="0s" duration="2s"><video ref="a1" offset="0s" duration="2s"><adjust-conform type="none"/></video></clip>"#,
    );
    assert!(d.contains("<clip "), "fixture replace did not apply");
    let (imp, _) = import(d.as_bytes(), Format::Fcpxml, None).unwrap();
    let s = imp.project.sequence(only_seq(&imp)).unwrap();
    assert!(!s.tracks(TrackKind::Video)[0].items[0].scale_to_frame);
}

#[test]
fn a_conform_on_the_clip_overrides_the_inner_video() {
    let d = doc("").replace(
        r#"<asset-clip ref="a1" name="UHD" offset="0s" duration="2s"><adjust-transform scale="1.5 1.5"/></asset-clip>"#,
        r#"<clip name="UHD" offset="0s" duration="2s"><adjust-conform type="fit"/><video ref="a1" offset="0s" duration="2s"><adjust-conform type="none"/></video></clip>"#,
    );
    assert!(d.contains("<clip "), "fixture replace did not apply");
    let (imp, _) = import(d.as_bytes(), Format::Fcpxml, None).unwrap();
    let s = imp.project.sequence(only_seq(&imp)).unwrap();
    assert!(s.tracks(TrackKind::Video)[0].items[0].scale_to_frame);
}

#[test]
fn an_inner_fill_is_reported_and_fitted_unless_the_clip_overrides_it() {
    let wrap = |outer: &str| {
        let d = doc("").replace(
            r#"<asset-clip ref="a1" name="UHD" offset="0s" duration="2s"><adjust-transform scale="1.5 1.5"/></asset-clip>"#,
            &format!(
                r#"<clip name="UHD" offset="0s" duration="2s">{outer}<video ref="a1" offset="0s" duration="2s"><adjust-conform type="fill"/></video></clip>"#
            ),
        );
        assert!(d.contains("<clip "), "fixture replace did not apply");
        let (imp, rep) = import(d.as_bytes(), Format::Fcpxml, None).unwrap();
        let s = imp.project.sequence(only_seq(&imp)).unwrap();
        (s.tracks(TrackKind::Video)[0].items[0].scale_to_frame, rep)
    };
    let (fit, rep) = wrap("");
    assert!(fit && warned(&rep), "{rep}");
    let (fit, rep) = wrap(r#"<adjust-conform type="none"/>"#);
    assert!(!fit && !warned(&rep), "{rep}");
}
