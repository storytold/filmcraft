//! FCPXML: a hand-written document (from the public FCPXML element reference) with connected
//! clips, a transition, a retimed clip, a gap and a compound clip; plus export → import round trips.

use crate::support;

use filmcraft_interchange::{ExportOptions, FcpxmlVersion, Format, detect, import};
use filmcraft_project::{ItemKind, Keyframe, Label, Marker, MarkerId, MarkerKind, MediaRef, Param, ParamValue, Project, Sequence, TrackKind, TransitionAlign};
use filmcraft_time::FrameRate;
use proptest::prelude::*;
use support::*;

/// Frame `n` at 23.976 as an FCPXML time, offset by `base` frames.
fn ft(n: i64) -> String {
    format!("{}/24000s", n * 1001)
}

fn doc() -> String {
    let tc = 86_400; // 01:00:00:00 at 23.976 NDF
    let tm_t = format!("{}/24000s", 3610 * 24000 + 48 * 1001);
    let tm_v = format!("{}/24000s", 3610 * 24000 + 96 * 1001);
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE fcpxml>
<fcpxml version="1.10">
  <resources>
    <format id="r1" frameDuration="1001/24000s" width="1920" height="1080"/>
    <asset id="r2" name="Pier" start="0s" duration="{d240}" hasVideo="1" hasAudio="1" format="r1" audioChannels="2" audioRate="48000">
      <media-rep kind="original-media" src="file:///Media/pier%20wide.mov"/>
    </asset>
    <asset id="r3" name="Boats" start="3600s" duration="120s" hasVideo="1" format="r1">
      <media-rep kind="original-media" src="boats.mov"/>
    </asset>
    <asset id="r4" name="Theme" start="0s" duration="60s" hasAudio="1" audioRate="44100">
      <media-rep kind="original-media" src="file:///Media/theme.wav"/>
    </asset>
    <effect id="r5" name="Cross Dissolve" uid="example.dissolve"/>
    <media id="r6" name="Compound">
      <sequence format="r1" tcStart="0s">
        <spine>
          <asset-clip ref="r3" name="Boats" offset="0s" start="3600s" duration="{d48}"/>
        </spine>
      </sequence>
    </media>
  </resources>
  <library>
    <event name="Day 1">
      <project name="Harbour">
        <sequence format="r1" tcStart="{tc0}" tcFormat="NDF" audioRate="48k">
          <spine>
            <asset-clip ref="r2" name="Pier" offset="{tc0}" start="{d24}" duration="{d72}">
              <adjust-transform position="10 -5" scale="1.5 1.5" rotation="90"/>
              <asset-clip ref="r4" lane="-1" name="Theme" offset="{d48}" start="0s" duration="{d96}">
                <adjust-volume amount="-6dB"/>
              </asset-clip>
              <marker start="{d48}" duration="{d1}" value="Seagull" note="nice"/>
            </asset-clip>
            <transition name="Cross Dissolve" offset="{t60}" duration="{d24}">
              <filter-video ref="r5" name="Cross Dissolve"/>
            </transition>
            <asset-clip ref="r3" name="Boats" offset="{t72}" start="3610s" duration="{d48}">
              <timeMap>
                <timept time="3610s" value="3610s" interp="linear"/>
                <timept time="{tm_t}" value="{tm_v}" interp="linear"/>
              </timeMap>
              <asset-clip ref="r2" lane="1" name="Pier Insert" offset="3610s" start="0s" duration="{d24}" srcEnable="video">
                <adjust-blend amount="0.5">
                  <param name="amount">
                    <keyframeAnimation>
                      <keyframe time="0s" value="0"/>
                      <keyframe time="{d12}" value="1"/>
                    </keyframeAnimation>
                  </param>
                </adjust-blend>
              </asset-clip>
            </asset-clip>
            <gap name="Gap" offset="{t120}" start="3600s" duration="{d48}">
              <ref-clip ref="r6" lane="1" name="Compound" offset="3600s" start="0s" duration="{d48}"/>
            </gap>
          </spine>
        </sequence>
      </project>
    </event>
  </library>
</fcpxml>
"#,
        tc0 = ft(tc),
        t60 = ft(tc + 60),
        t72 = ft(tc + 72),
        t120 = ft(tc + 120),
        d1 = ft(1),
        d12 = ft(12),
        d24 = ft(24),
        d48 = ft(48),
        d72 = ft(72),
        d96 = ft(96),
        d240 = ft(240),
    )
}

#[test]
fn self_referencing_compound_media_is_ignored_without_recursing() {
    let xml = r#"<fcpxml version="1.10">
      <resources>
        <format id="r1" frameDuration="1/24s" width="1920" height="1080"/>
        <media id="r2" name="Loop"><sequence format="r1"><spine>
          <ref-clip ref="r2" offset="0s" start="0s" duration="1s"/>
        </spine></sequence></media>
      </resources>
      <library><event><project name="P"><sequence format="r1"><spine>
        <ref-clip ref="r2" offset="0s" start="0s" duration="1s"/>
      </spine></sequence></project></event></library>
    </fcpxml>"#;
    let (imported, report) = import(xml.as_bytes(), Format::Fcpxml, None).unwrap();
    assert!(!imported.sequences.is_empty());
    assert!(report.mentions("recursive FCPXML media"), "{report:?}");
}

#[test]
fn nested_media_preserves_clip_conform_and_inherited_video_adjustments() {
    let xml = r#"<fcpxml version="1.10"><resources>
      <format id="f" frameDuration="1/24s" width="1920" height="1080"/>
      <asset id="a" name="Picture" hasVideo="1" format="f"><media-rep src="picture.mov"/></asset>
      <media id="m" name="Compound"><sequence format="f"><spine>
        <asset-clip ref="a" name="Default fit" duration="1s"/>
        <asset-clip ref="a" name="Explicit none" duration="1s"><adjust-conform type="none"/></asset-clip>
        <asset-clip ref="a" name="Fill fallback" duration="1s"><adjust-conform type="fill"/></asset-clip>
        <clip name="Inherited none" duration="1s"><video ref="a"><adjust-conform type="none"/></video></clip>
        <clip name="Outer fit" duration="1s"><adjust-conform type="fit"/><video ref="a"><adjust-conform type="none"/></video></clip>
      </spine></sequence></media>
      </resources><project name="P"><sequence format="f"><spine>
        <ref-clip ref="m" duration="5s"/>
      </spine></sequence></project></fcpxml>"#;
    let (imported, report) = import(xml.as_bytes(), Format::Fcpxml, None).unwrap();
    let compound_id = imported.project.sequences().find(|item| item.name == "Compound").unwrap().id;
    let compound = imported.project.sequence(compound_id).unwrap();
    let fitted = |name: &str| compound.video_tracks.iter().flat_map(|track| &track.items).find(|clip| clip.name == name).unwrap().scale_to_frame;
    assert!(fitted("Default fit"));
    assert!(!fitted("Explicit none"));
    assert!(fitted("Fill fallback"));
    assert!(!fitted("Inherited none"));
    assert!(fitted("Outer fit"));
    assert!(report.mentions("adjust-conform \"fill\" is not supported"), "{report:?}");
}

#[test]
fn nested_import_keeps_project_reference_conform_separate_from_resource_conform() {
    let xml = r#"<fcpxml version="1.10"><resources>
      <format id="f" frameDuration="1/24s" width="1920" height="1080"/>
      <asset id="a" name="Picture" hasVideo="1" duration="2s" format="f" src="picture.mov"/>
      <media id="m" name="Compound"><sequence format="f"><spine>
        <asset-clip ref="a" name="Resource native pixels" duration="1s"><adjust-conform type="none"/></asset-clip>
      </spine></sequence></media>
    </resources><project name="P"><sequence format="f"><spine>
      <ref-clip ref="m" name="Project fit" duration="1s"/>
    </spine></sequence></project></fcpxml>"#;
    let (imported, _) = import(xml.as_bytes(), Format::Fcpxml, None).unwrap();
    let compound = imported.project.sequences().find(|item| item.name == "Compound").unwrap();
    let compound_sequence = imported.project.sequence(compound.id).unwrap();
    assert!(!compound_sequence.video_tracks.iter().flat_map(|track| &track.items).find(|clip| clip.name == "Resource native pixels").unwrap().scale_to_frame);
    let project = imported.project.sequences().find(|item| item.name == "P").unwrap();
    let project_sequence = imported.project.sequence(project.id).unwrap();
    assert!(project_sequence.video_tracks.iter().flat_map(|track| &track.items).find(|clip| clip.name == "Project fit").unwrap().scale_to_frame);
}

#[test]
fn media_cut_off_by_the_depth_limit_is_complete_when_reached_higher_up() {
    // m0 … m64 nest one inside the next. Project A reaches m63 at the depth limit, so m64 is left
    // out of it; project B refers to m63 directly, where m64 fits, and must not get the cut-off copy.
    let mut media = String::new();
    for i in 0..64 {
        media.push_str(&format!(
            r#"<media id="m{i}" name="M{i}"><sequence format="r1"><spine><ref-clip ref="m{}" offset="0s" start="0s" duration="1s"/></spine></sequence></media>"#,
            i + 1
        ));
    }
    media.push_str(r#"<media id="m64" name="M64"><sequence format="r1"><spine/></sequence></media>"#);
    let later_reference = format!(
        "{}<ref-clip ref=\"m63\" offset=\"0s\" start=\"0s\" duration=\"1s\"/>{}",
        "<gap offset=\"0s\" duration=\"1s\"><spine lane=\"1\">".repeat(3),
        "</spine></gap>".repeat(3)
    );
    let xml = format!(
        r#"<fcpxml version="1.10"><resources><format id="r1" frameDuration="1/24s" width="1920" height="1080"/>{media}</resources>
        <library><event>
          <project name="A"><sequence format="r1"><spine><ref-clip ref="m0" offset="0s" start="0s" duration="1s"/></spine></sequence></project>
          <project name="B"><sequence format="r1"><spine>{later_reference}</spine></sequence></project>
        </event></library></fcpxml>"#
    );
    let (imp, rep) = import(xml.as_bytes(), Format::Fcpxml, None).unwrap();
    assert!(rep.mentions("nested too deeply"), "{rep:?}");
    let m63 = imp.project.sequences().find(|i| i.name == "M63").and_then(|i| imp.project.sequence(i.id)).unwrap();
    assert_eq!(m63.video_tracks[0].items.len(), 1, "M63 keeps its nested M64");
}

#[test]
fn audio_only_nested_media_reimport_keeps_parent_audio_without_video() {
    let mut media = String::new();
    for i in 0..64 {
        media.push_str(&format!(
            r#"<media id="m{i}" name="M{i}"><sequence format="r1"><spine><ref-clip ref="m{}" offset="0s" start="0s" duration="1s"/></spine></sequence></media>"#,
            i + 1
        ));
    }
    media.push_str(r#"<media id="m64" name="M64"><sequence format="r1"><spine><asset-clip ref="audio" srcEnable="audio" name="Audio" offset="0s" start="0s" duration="1s"/></spine></sequence></media>"#);
    let xml = format!(
        r#"<fcpxml version="1.10"><resources>
          <format id="r1" frameDuration="1/24s" width="1920" height="1080"/>
          <asset id="audio" name="Audio" hasAudio="1" audioRate="48k"><media-rep src="audio.wav"/></asset>
          {media}
        </resources><library><event>
          <project name="A"><sequence format="r1"><spine><ref-clip ref="m0" offset="0s" start="0s" duration="1s"/></spine></sequence></project>
          <project name="B"><sequence format="r1"><spine><ref-clip ref="m63" offset="0s" start="0s" duration="1s"/></spine></sequence></project>
        </event></library></fcpxml>"#
    );
    let (imported, report) = import(xml.as_bytes(), Format::Fcpxml, None).unwrap();
    assert!(report.mentions("nested too deeply"), "{report:?}");
    let sequence_id = imported.project.sequences().find(|item| item.name == "M63").unwrap().id;
    let sequence = imported.project.sequence(sequence_id).unwrap();
    assert!(sequence.video_tracks.iter().all(|track| track.items.is_empty()));
    assert_eq!(sequence.audio_tracks.iter().map(|track| track.items.len()).sum::<usize>(), 1);

    let parent_id = imported.project.sequences().find(|item| item.name == "B").unwrap().id;
    let parent = imported.project.sequence(parent_id).unwrap();
    assert!(parent.video_tracks.iter().all(|track| track.items.is_empty()));
    assert_eq!(parent.audio_tracks.iter().map(|track| track.items.len()).sum::<usize>(), 1);
    assert_eq!(parent.audio_tracks[0].items[0].item, sequence_id);
}

#[test]
fn video_is_restored_through_audio_bearing_parents_after_shallow_reimport() {
    let mut media = String::new();
    for i in 0..64 {
        let body = if i == 63 {
            r#"<asset-clip ref="audio" srcEnable="audio" name="Immediate audio" duration="1s"/><ref-clip ref="m64" name="Truncated picture" duration="1s"/>"#
                .to_string()
        } else {
            format!(r#"<ref-clip ref="m{}" duration="1s"/>"#, i + 1)
        };
        media.push_str(&format!(r#"<media id="m{i}" name="M{i}"><sequence><spine>{body}</spine></sequence></media>"#));
    }
    media.push_str(
        r#"<media id="m64" name="M64"><sequence><spine><asset-clip ref="picture" name="Picture" duration="1s"/></spine></sequence></media>
        <asset id="audio" name="Audio" hasAudio="1" src="audio.wav"/>
        <asset id="picture" name="Picture" hasVideo="1" src="picture.mov"/>"#,
    );
    let xml = format!(
        r#"<fcpxml version="1.10"><resources>{media}</resources>
        <project name="Deep"><sequence><spine><ref-clip ref="m0" name="Deep parent" duration="1s"/></spine></sequence></project>
        <project name="Shallow"><sequence><spine><ref-clip ref="m63" name="Shallow parent" duration="1s"/></spine></sequence></project></fcpxml>"#
    );
    let (imported, report) = import(xml.as_bytes(), Format::Fcpxml, None).unwrap();
    assert!(report.mentions("nested too deeply"), "{report:?}");
    let parent_id = imported.project.sequences().find(|item| item.name == "Deep").unwrap().id;
    let parent = imported.project.sequence(parent_id).unwrap();
    assert!(parent.video_tracks.iter().flat_map(|track| &track.items).any(|clip| clip.name == "Deep parent"));
    let sequence_id = imported.project.sequences().find(|item| item.name == "M63").unwrap().id;
    let sequence = imported.project.sequence(sequence_id).unwrap();
    assert!(sequence.video_tracks.iter().flat_map(|track| &track.items).any(|clip| clip.name == "Truncated picture"));
}

#[test]
fn shallower_reimport_rejects_cached_nested_sequence_cycles() {
    let mut media = String::new();
    for i in 0..65 {
        media.push_str(&format!(
            r#"<media id="m{i}" name="M{i}"><sequence><spine><ref-clip ref="m{}" duration="1s"/></spine></sequence></media>"#,
            (i + 1) % 65
        ));
    }
    let xml = format!(
        r#"<fcpxml version="1.10"><resources>{media}</resources>
        <project name="A"><sequence><spine><ref-clip ref="m0" duration="1s"/></spine></sequence></project>
        <project name="B"><sequence><spine><ref-clip ref="m63" duration="1s"/></spine></sequence></project></fcpxml>"#
    );
    let (imported, report) = import(xml.as_bytes(), Format::Fcpxml, None).unwrap();
    assert!(report.mentions("cached dependency cycle"), "{report:?}");

    fn visit(
        project: &Project,
        id: filmcraft_project::ItemId,
        active: &mut std::collections::HashSet<filmcraft_project::ItemId>,
        done: &mut std::collections::HashSet<filmcraft_project::ItemId>,
    ) {
        if done.contains(&id) {
            return;
        }
        assert!(active.insert(id), "the imported sequence graph contains a cycle at {id:?}");
        if let Some(sequence) = project.sequence(id) {
            for item in sequence.all_tracks().flat_map(|track| &track.items) {
                visit(project, item.item, active, done);
            }
        }
        active.remove(&id);
        done.insert(id);
    }
    let mut active = std::collections::HashSet::new();
    let mut done = std::collections::HashSet::new();
    for id in imported.project.items.keys().copied() {
        visit(&imported.project, id, &mut active, &mut done);
    }
}

#[test]
fn zero_duration_reference_does_not_create_a_cached_dependency_cycle() {
    let mut media = String::new();
    for i in 0..65 {
        let duration = if i == 62 { "0s" } else { "1s" };
        media.push_str(&format!(
            r#"<media id="m{i}" name="M{i}"><sequence><spine><ref-clip ref="m{}" duration="{duration}"/></spine></sequence></media>"#,
            (i + 1) % 65
        ));
    }
    let xml = format!(
        r#"<fcpxml version="1.10"><resources>{media}</resources>
        <project name="A"><sequence><spine><ref-clip ref="m0" duration="1s"/></spine></sequence></project>
        <project name="B"><sequence><spine><ref-clip ref="m63" duration="1s"/></spine></sequence></project></fcpxml>"#
    );
    let (imported, report) = import(xml.as_bytes(), Format::Fcpxml, None).unwrap();
    assert!(!report.mentions("cached dependency cycle"), "{report:?}");

    fn visit(
        project: &Project,
        id: filmcraft_project::ItemId,
        active: &mut std::collections::HashSet<filmcraft_project::ItemId>,
        done: &mut std::collections::HashSet<filmcraft_project::ItemId>,
    ) {
        if done.contains(&id) {
            return;
        }
        assert!(active.insert(id), "the imported sequence graph contains a cycle at {id:?}");
        if let Some(sequence) = project.sequence(id) {
            for item in sequence.all_tracks().flat_map(|track| &track.items) {
                visit(project, item.item, active, done);
            }
        }
        active.remove(&id);
        done.insert(id);
    }
    let mut active = std::collections::HashSet::new();
    let mut done = std::collections::HashSet::new();
    for id in imported.project.items.keys().copied() {
        visit(&imported.project, id, &mut active, &mut done);
    }
}

#[test]
fn cached_self_reference_is_skipped_while_reimporting_a_truncated_resource() {
    let mut media = String::new();
    for i in 0..63 {
        media.push_str(&format!(r#"<media id="m{i}" name="M{i}"><sequence><spine><ref-clip ref="m{}" duration="1s"/></spine></sequence></media>"#, i + 1));
    }
    media.push_str(
        r#"<media id="m63" name="M63"><sequence><spine>
          <ref-clip ref="m64" duration="1s"/><ref-clip ref="m63" duration="1s"/>
        </spine></sequence></media><media id="m64" name="M64"><sequence><spine/></sequence></media>"#,
    );
    let xml = format!(
        r#"<fcpxml version="1.10"><resources>{media}</resources>
        <project name="A"><sequence><spine><ref-clip ref="m0" duration="1s"/></spine></sequence></project>
        <project name="B"><sequence><spine><ref-clip ref="m63" duration="1s"/></spine></sequence></project></fcpxml>"#
    );
    let (imported, report) = import(xml.as_bytes(), Format::Fcpxml, None).unwrap();
    assert!(report.mentions("recursive FCPXML media"), "{report:?}");

    fn visit(
        project: &Project,
        id: filmcraft_project::ItemId,
        active: &mut std::collections::HashSet<filmcraft_project::ItemId>,
        done: &mut std::collections::HashSet<filmcraft_project::ItemId>,
    ) {
        if done.contains(&id) {
            return;
        }
        assert!(active.insert(id), "the imported sequence graph contains a cycle at {id:?}");
        if let Some(sequence) = project.sequence(id) {
            for item in sequence.all_tracks().flat_map(|track| &track.items) {
                visit(project, item.item, active, done);
            }
        }
        active.remove(&id);
        done.insert(id);
    }
    let mut active = std::collections::HashSet::new();
    let mut done = std::collections::HashSet::new();
    for id in imported.project.items.keys().copied() {
        visit(&imported.project, id, &mut active, &mut done);
    }
}

#[test]
fn media_cut_off_by_xml_layout_is_complete_when_revisited_at_the_same_media_depth() {
    // Both references have media-chain depth zero, but the first is reached through connected
    // clips. Its resource must not remain cached as complete after the XML-layout guard fires.
    for depth in [125, 126] {
        let nested = format!(
            "{}<ref-clip lane=\"1\" ref=\"m0\" offset=\"0s\" duration=\"1s\"/>{}",
            "<gap lane=\"1\" offset=\"0s\" duration=\"1s\">".repeat(depth),
            "</gap>".repeat(depth)
        );
        let xml = format!(
            r#"<fcpxml version="1.10"><resources>
          <format id="r1" frameDuration="1/24s" width="1920" height="1080"/>
          <media id="m0" name="M0"><sequence format="r1"><spine>
            <ref-clip ref="m1" offset="0s" duration="1s"/>
          </spine></sequence></media>
          <media id="m1" name="M1"><sequence format="r1"><spine/></sequence></media>
        </resources><library><event>
          <project name="A"><sequence format="r1"><spine>{nested}</spine></sequence></project>
          <project name="B"><sequence format="r1"><spine>
            <ref-clip ref="m0" offset="0s" duration="1s"/>
          </spine></sequence></project>
        </event></library></fcpxml>"#
        );
        let (imp, rep) = import(xml.as_bytes(), Format::Fcpxml, None).unwrap();
        assert!(rep.mentions("XML") && rep.mentions("nested"), "{rep:?}");
        let m0 = imp.project.sequences().find(|i| i.name == "M0").and_then(|i| imp.project.sequence(i.id)).unwrap();
        assert_eq!(m0.video_tracks[0].items.len(), 1, "M0 keeps its nested M1 after the shallower revisit");
    }
}

#[test]
fn xml_only_retry_can_move_to_a_deeper_media_depth_without_nested_media() {
    let nested_reference = format!(
        "{}<ref-clip lane=\"1\" ref=\"m0\" offset=\"0s\" duration=\"1s\"/>{}",
        "<gap lane=\"1\" offset=\"0s\" duration=\"1s\"><spine lane=\"1\">".repeat(63),
        "</spine></gap>".repeat(63)
    );
    let resources = r#"<resources>
          <format id="f" frameDuration="1/24s" width="1920" height="1080"/>
          <asset id="a" name="Picture" hasVideo="1" duration="2s" format="f" src="picture.mov"/>
          <media id="m0" name="M0"><sequence format="f"><spine>
            <asset-clip ref="a" name="Connected picture" lane="1" duration="1s"/>
          </spine></sequence></media>
          <media id="m1" name="M1"><sequence format="f"><spine><ref-clip ref="m0" duration="1s"/></spine></sequence></media>
        </resources>"#;
    let deep_xml = format!(
        r#"<fcpxml version="1.10">{resources}<library><event>
          <project name="Deep"><sequence format="f"><spine>{nested_reference}</spine></sequence></project>
        </event></library></fcpxml>"#
    );
    let (deep_import, _) = import(deep_xml.as_bytes(), Format::Fcpxml, None).unwrap();
    let first_m0 = deep_import.project.sequences().find(|item| item.name == "M0").and_then(|item| deep_import.project.sequence(item.id)).unwrap();
    assert!(first_m0.video_tracks.iter().flat_map(|track| &track.items).all(|clip| clip.name != "Connected picture"));
    let xml = format!(
        r#"<fcpxml version="1.10">{resources}<library><event>
          <project name="Deep"><sequence format="f"><spine>{nested_reference}</spine></sequence></project>
          <project name="Shallow"><sequence format="f"><spine><ref-clip ref="m1" duration="1s"/></spine></sequence></project>
        </event></library></fcpxml>"#
    );
    let (imported, report) = import(xml.as_bytes(), Format::Fcpxml, None).unwrap();
    assert!(report.mentions("XML") && report.mentions("nested"), "{report}");
    let m0 = imported.project.sequences().find(|item| item.name == "M0").and_then(|item| imported.project.sequence(item.id)).unwrap();
    assert!(m0.video_tracks.iter().flat_map(|track| &track.items).any(|clip| clip.name == "Connected picture"));
}

#[test]
fn shallower_media_retry_does_not_replace_a_complete_layout_with_a_worse_xml_layout() {
    let mut media = String::new();
    for i in 0..63 {
        media.push_str(&format!(r#"<media id="m{i}" name="M{i}"><sequence><spine><ref-clip ref="m{}" duration="1s"/></spine></sequence></media>"#, i + 1));
    }
    media.push_str(
        r#"<media id="m63" name="M63"><sequence><spine>
          <asset-clip ref="picture" name="Keep picture" duration="1s"/>
          <ref-clip ref="m64" duration="1s"/>
        </spine></sequence></media>
        <media id="m64" name="M64"><sequence><spine/></sequence></media>
        <asset id="picture" name="Picture" hasVideo="1" duration="2s" src="picture.mov"/>"#,
    );
    let deep_reference =
        format!("{}<ref-clip ref=\"m63\" duration=\"1s\"/>{}", "<gap lane=\"1\" duration=\"1s\"><spine lane=\"1\">".repeat(55), "</spine></gap>".repeat(55));
    let xml = format!(
        r#"<fcpxml version="1.10"><resources>{media}</resources><library><event>
          <project name="First"><sequence><spine><ref-clip ref="m0" duration="1s"/></spine></sequence></project>
          <project name="Deep revisit"><sequence><spine>{deep_reference}</spine></sequence></project>
        </event></library></fcpxml>"#
    );
    let (imported, report) = import(xml.as_bytes(), Format::Fcpxml, None).unwrap();
    assert!(report.mentions("nested too deeply"), "{report}");
    let m63 = imported.project.sequences().find(|item| item.name == "M63").and_then(|item| imported.project.sequence(item.id)).unwrap();
    assert!(
        m63.video_tracks.iter().flat_map(|track| &track.items).any(|clip| clip.name == "Keep picture"),
        "clips={:?}; report={report}",
        m63.video_tracks.iter().flat_map(|track| &track.items).map(|clip| &clip.name).collect::<Vec<_>>()
    );
}

#[test]
fn depth_limited_reference_is_retried_after_its_target_becomes_available() {
    let mut media = String::new();
    for i in 0..63 {
        media.push_str(&format!(r#"<media id="m{i}" name="M{i}"><sequence><spine><ref-clip ref="m{}" duration="1s"/></spine></sequence></media>"#, i + 1));
    }
    media.push_str(
        r#"<media id="m63" name="M63"><sequence><spine>
          <ref-clip ref="m64" name="Deferred target" duration="1s"/>
          <transition name="Cross Dissolve" offset="1s" duration="1/24s"/>
          <asset-clip ref="picture" name="Adjacent" offset="1s" duration="1s"/>
          <gap offset="3s" duration="2s"><spine lane="1">
            <ref-clip ref="m65" name="Deferred pair first" duration="1s"/>
            <transition name="Cross Dissolve" offset="1s" duration="1/24s"/>
            <ref-clip ref="m66" name="Deferred pair second" offset="1s" duration="1s"/>
          </spine></gap>
          <gap offset="6s" duration="1s"><spine lane="1">
            <ref-clip ref="m67" name="Trailing deferred target" duration="1s"/>
            <transition name="Cross Dissolve" offset="23/24s" duration="1/24s"/>
          </spine></gap>
        </spine></sequence></media>
        <media id="m64" name="M64"><sequence><spine>
          <asset-clip ref="picture" name="Recovered target" duration="1s"/>
        </spine></sequence></media>
        <media id="m65" name="M65"><sequence><spine>
          <asset-clip ref="picture" name="Recovered pair first" duration="1s"/>
        </spine></sequence></media>
        <media id="m66" name="M66"><sequence><spine>
          <asset-clip ref="picture" name="Recovered pair second" duration="1s"/>
        </spine></sequence></media>
        <media id="m67" name="M67"><sequence><spine>
          <asset-clip ref="picture" name="Recovered trailing target" duration="1s"/>
        </spine></sequence></media>
        <asset id="picture" name="Picture" hasVideo="1" duration="2s" src="picture.mov"/>"#,
    );
    let xml = format!(
        r#"<fcpxml version="1.10"><resources>{media}</resources>
          <project name="Deep"><sequence><spine><ref-clip ref="m0" duration="1s"/></spine></sequence></project>
        </fcpxml>"#
    );
    let (imported, report) = import(xml.as_bytes(), Format::Fcpxml, None).unwrap();
    assert!(report.mentions("nested too deeply"), "{report}");
    let m63 = imported.project.sequences().find(|item| item.name == "M63").and_then(|item| imported.project.sequence(item.id)).unwrap();
    let m64 = imported.project.sequences().find(|item| item.name == "M64").unwrap();
    assert!(
        m63.video_tracks.iter().flat_map(|track| &track.items).any(|clip| clip.item == m64.id),
        "clips={:?}; report={report}",
        m63.video_tracks.iter().flat_map(|track| &track.items).map(|clip| &clip.name).collect::<Vec<_>>()
    );
    let transitions: Vec<_> = m63.video_tracks.iter().flat_map(|track| &track.transitions).collect();
    assert_eq!(transitions.len(), 3, "tracks={:?}", m63.video_tracks);
    for (track_index, track) in m63.video_tracks.iter().enumerate() {
        for transition in &track.transitions {
            for endpoint in [transition.from, transition.to].into_iter().flatten() {
                assert!(
                    track.items.iter().any(|clip| clip.id == endpoint),
                    "transition endpoint {endpoint:?} must stay with its clips on video track {track_index}"
                );
            }
        }
    }
    let clips: Vec<_> = m63.video_tracks.iter().flat_map(|track| &track.items).collect();
    let pair_ids: Vec<_> =
        clips.iter().filter(|clip| matches!(clip.name.as_str(), "Deferred pair first" | "Deferred pair second")).map(|clip| clip.id).collect();
    assert_eq!(pair_ids.len(), 2);
    assert!(
        transitions
            .iter()
            .any(|transition| { matches!((transition.from, transition.to), (Some(from), Some(to)) if pair_ids.contains(&from) && pair_ids.contains(&to)) })
    );
    let trailing_id = clips.iter().find(|clip| clip.name == "Trailing deferred target").unwrap().id;
    assert!(
        transitions
            .iter()
            .any(|transition| { transition.from == Some(trailing_id) && transition.to.is_none() && transition.align == TransitionAlign::EndAtCut })
    );
    let m64_sequence = imported.project.sequence(m64.id).unwrap();
    assert!(m64_sequence.video_tracks.iter().flat_map(|track| &track.items).any(|clip| clip.name == "Recovered target"));
}

#[test]
fn parent_rebuild_after_incomplete_import_does_not_restore_duplicate_audio() {
    let mut media = String::new();
    for i in 0..39 {
        media.push_str(&format!(
            r#"<media id="m{i}" name="M{i}"><sequence><spine><ref-clip ref="m{}" srcEnable="audio" duration="1s"/></spine></sequence></media>"#,
            i + 1
        ));
    }
    media.push_str(
        r#"<media id="m39" name="M39"><sequence><spine><asset-clip ref="audio" srcEnable="audio" duration="1s"/></spine></sequence></media>
        <asset id="audio" name="Audio" hasAudio="1" duration="2s" src="audio.wav"/>"#,
    );
    let nested = format!(
        "{}<ref-clip lane=\"1\" ref=\"m0\" srcEnable=\"audio\" duration=\"1s\"/>{}",
        "<gap lane=\"1\" offset=\"0s\" duration=\"1s\">".repeat(126),
        "</gap>".repeat(126)
    );
    let xml = format!(
        r#"<fcpxml version="1.10"><resources>{media}</resources><library><event>
          <project name="Deep"><sequence><spine>{nested}</spine></sequence></project>
          <project name="Shallow"><sequence><spine><ref-clip ref="m0" srcEnable="audio" duration="1s"/></spine></sequence></project>
        </event></library></fcpxml>"#
    );
    let (imported, report) = import(xml.as_bytes(), Format::Fcpxml, None).unwrap();
    assert!(report.mentions("XML") && report.mentions("nested"), "{report}");
    let parent = imported.project.sequences().find(|item| item.name == "M0").and_then(|item| imported.project.sequence(item.id)).unwrap();
    let audio: Vec<_> = parent.audio_tracks.iter().flat_map(|track| &track.items).collect();
    assert_eq!(audio.len(), 1, "the rebuilt parent has exactly one recovered audio reference");
}

#[test]
fn truncated_children_restore_audio_only_and_negative_lane_references() {
    let mut media = String::new();
    for i in 0..64 {
        media.push_str(&format!(
            r#"<media id="m{i}" name="M{i}"><sequence format="r1"><spine><ref-clip ref="m{}" offset="0s" start="0s" duration="1s"/></spine></sequence></media>"#,
            i + 1
        ));
    }
    media.push_str(
        r#"<media id="m64" name="M64"><sequence format="r1"><spine><asset-clip ref="a0" name="Nested audio" offset="0s" start="0s" duration="1s" srcEnable="audio"/></spine></sequence></media>
        <asset id="a0" name="Tone" start="0s" duration="10s" hasAudio="1" src="tone.wav"/>
        <asset id="v0" name="Picture" start="0s" duration="10s" hasVideo="1" src="picture.mov"/>"#,
    );
    let xml = format!(
        r#"<!DOCTYPE fcpxml><fcpxml version="1.10"><resources><format id="r1" frameDuration="1/24s" width="1920" height="1080"/>{media}</resources>
        <library><event>
          <project name="A"><sequence format="r1"><spine>
            <asset-clip ref="v0" name="Picture holder" offset="0s" start="0s" duration="1s">
              <spine lane="-2"><ref-clip ref="m0" name="Negative lane" offset="0s" start="0s" duration="1s"/></spine>
            </asset-clip>
            <ref-clip ref="m0" name="Audio enabled" offset="1s" start="0s" duration="1s" srcEnable="audio">
              <timeMap><timept time="1s" value="3s"/><timept time="2s" value="3s"/></timeMap>
            </ref-clip>
          </spine></sequence></project>
          <project name="B"><sequence format="r1"><spine><ref-clip ref="m63" offset="0s" start="0s" duration="1s"/></spine></sequence></project>
        </event></library></fcpxml>"#
    );
    let (imported, report) = import(xml.as_bytes(), Format::Fcpxml, None).unwrap();
    assert!(report.mentions("nested too deeply"), "{report}");
    let sequence = imported.project.sequences().find(|item| item.name == "A").and_then(|item| imported.project.sequence(item.id)).unwrap();
    let audio: Vec<_> = sequence.audio_tracks.iter().flat_map(|track| &track.items).collect();
    assert_eq!(audio.len(), 2, "both deferred audio-only references must be restored; report={report}");
    assert!(audio.iter().any(|clip| clip.name == "Audio enabled" && clip.link.is_some()));
    assert!(audio.iter().any(|clip| clip.name == "Negative lane" && clip.link.is_some()));
    assert_eq!(
        audio.iter().find(|clip| clip.name == "Audio enabled").and_then(|clip| clip.frame_hold),
        Some(filmcraft_time::Tick(3 * filmcraft_time::TICKS_PER_SECOND))
    );
    assert!(sequence.audio_tracks.get(1).is_some_and(|track| track.items.iter().any(|clip| clip.name == "Negative lane")));
}

#[test]
fn golden_connected_clips() {
    let d = doc();
    assert_eq!(detect(d.as_bytes(), Some("fcpxml")), Some(Format::Fcpxml));
    let (imp, rep) = import(d.as_bytes(), Format::Fcpxml, Some("/proj")).unwrap();
    let p = &imp.project;
    let sid = only_seq(&imp);
    assert_eq!(p.item(sid).unwrap().name, "Harbour");
    let s = p.sequence(sid).unwrap();
    let r = FrameRate::FPS_23_976;
    assert_eq!(s.settings.frame_rate, r);
    assert_eq!(s.start_timecode, 86_400);

    assert_connected_primary_video(p, s, r);
    assert_connected_secondary_video(p, s, r);
    assert_connected_audio_markers_and_bins(p, s, r, &rep);
}

fn assert_connected_primary_video(p: &Project, s: &Sequence, r: FrameRate) {
    let v1 = &s.video_tracks[0];
    assert_eq!(v1.items.len(), 2);
    let (pier, boats) = (&v1.items[0], &v1.items[1]);
    assert_eq!((pier.start, pier.duration, pier.source_in), (r.tick_of(0), r.tick_of(72), r.tick_of(24)));
    assert_eq!(media_key(p, pier.item), "/Media/pier wide.mov");
    let pos = pier.effect("motion").unwrap().param("position").unwrap().value.as_vec2().unwrap();
    assert!((pos.x - 1068.0).abs() < 1e-9 && (pos.y - 594.0).abs() < 1e-9, "{pos:?}");
    assert_eq!(pier.effect("motion").unwrap().param("scale").unwrap().value, ParamValue::Float(150.0));
    assert_eq!(pier.effect("motion").unwrap().param("rotation").unwrap().value, ParamValue::Float(-90.0));
    // retimed clip: 2x, source in = 10 s into an asset whose timecode starts at 3600 s
    assert_eq!(boats.speed, 2.0);
    assert_eq!(boats.source_in, filmcraft_time::Tick(10 * filmcraft_time::TICKS_PER_SECOND));
    assert_eq!(media_key(p, boats.item), "/proj/boats.mov");
    let t = &v1.transitions[0];
    assert_eq!((t.start, t.duration, t.from, t.to, t.align), (r.tick_of(60), r.tick_of(24), Some(pier.id), Some(boats.id), TransitionAlign::CenterAtCut));
}

fn assert_connected_secondary_video(p: &Project, s: &Sequence, r: FrameRate) {
    // connected video on lane 1 (V2) with keyframed opacity; compound clip in a gap
    let v2 = &s.video_tracks[1];
    assert_eq!(v2.items.len(), 2);
    assert_eq!((v2.items[0].start, v2.items[0].duration), (r.tick_of(72), r.tick_of(24)));
    let op = v2.items[0].effect("opacity").unwrap().param("opacity").unwrap();
    assert_eq!(op.keyframes.len(), 2);
    assert_eq!(op.keyframes[1].value, ParamValue::Float(100.0));
    assert_eq!(op.keyframes[1].time, r.tick_of(12));
    assert_eq!(v2.items[1].start, r.tick_of(120));
    assert!(matches!(p.item(v2.items[1].item).unwrap().kind, ItemKind::Sequence(_)));
    assert_eq!(p.item(v2.items[1].item).unwrap().name, "Compound");
}

fn assert_connected_audio_markers_and_bins(p: &Project, s: &Sequence, r: FrameRate, rep: &filmcraft_interchange::Report) {
    // audio: pier's own audio on A1 (linked), the lane -1 music pushed to A2 by the overlap
    let a1 = &s.audio_tracks[0].items;
    let pier_link = s.video_tracks[0].items[0].link;
    assert_eq!(a1.len(), 1);
    assert_eq!(a1[0].link, pier_link);
    assert!(pier_link.is_some());
    let theme = &s.audio_tracks[1].items[0];
    assert_eq!((theme.start, theme.duration), (r.tick_of(24), r.tick_of(96)));
    assert_eq!(theme.effect("volume").unwrap().param("level").unwrap().value, ParamValue::Float(-6.0));
    assert!(p.item(theme.item).unwrap().as_media().unwrap().info.video.is_none());
    // the boats asset has no audio: nothing on audio from it
    let boats = s.video_tracks[0].items[1].item;
    assert!(s.audio_tracks.iter().flat_map(|t| &t.items).all(|i| i.item != boats));
    // marker on a primary element is a timeline marker
    assert_eq!(s.markers.len(), 1);
    assert_eq!(
        (s.markers[0].name.as_str(), s.markers[0].comment.as_str(), s.markers[0].start, s.markers[0].duration),
        ("Seagull", "nice", r.tick_of(24), filmcraft_time::Tick::ZERO)
    );
    // event became a bin
    assert!(p.root.children.iter().any(|c| matches!(c, filmcraft_project::BinEntry::Bin(b) if b.name == "Day 1")));
    assert!(!rep.has_warnings(), "{rep}");
    let m = p.items.values().find(|i| i.name == "Boats").unwrap().as_media().unwrap();
    assert!(matches!(&m.media, MediaRef::File { path } if path == "/proj/boats.mov"));
}

#[test]
fn hostile_lane_numbers_do_not_create_sparse_tracks() {
    let d = doc().replace("lane=\"-1\"", "lane=\"-2147483648\"").replace("lane=\"1\"", "lane=\"2147483647\"");
    let (imp, rep) = import(d.as_bytes(), Format::Fcpxml, Some("/proj")).unwrap();
    let s = imp.project.sequence(only_seq(&imp)).unwrap();
    assert!(s.video_tracks.len() <= 256);
    assert!(s.audio_tracks.len() <= 256);
    assert!(rep.has_warnings());
}

/// A `lane` that is not an integer that fits (`1.5`, `99999999999`) used to drop the clip without a word.
#[test]
fn a_lane_that_is_not_an_i32_is_reported_not_silently_dropped() {
    for bad in ["1.5", "99999999999", "x"] {
        let d = doc().replace("lane=\"1\"", &format!("lane=\"{bad}\""));
        let (_, rep) = import(d.as_bytes(), Format::Fcpxml, Some("/proj")).unwrap();
        assert!(rep.warnings().any(|w| w.message.contains(&format!("lane \"{bad}\""))), "{bad}: {rep}");
    }
}

#[test]
fn connected_lane_whitespace_is_accepted_and_non_integer_values_stay_invalid() {
    let xml = doc().replace("lane=\"1\"", "lane=\" 1 \"");
    let (imported, report) = import(xml.as_bytes(), Format::Fcpxml, None).unwrap();
    assert!(!report.mentions("invalid lane"), "{report}");
    let project = imported.project.sequences().find(|item| item.name == "Harbour").unwrap();
    let sequence = imported.project.sequence(project.id).unwrap();
    assert!(sequence.video_tracks.iter().flat_map(|track| &track.items).any(|clip| clip.name == "Pier Insert"));

    let xml = doc().replace("lane=\"1\"", "lane=\"1.5\"");
    let (_, report) = import(xml.as_bytes(), Format::Fcpxml, None).unwrap();
    assert!(report.mentions("lane \"1.5\""), "{report}");
}

/// Final Cut writes slideshow stills directly as video elements, including zero-duration assets.
#[test]
fn standalone_video_stills_keep_timing_paths_and_transitions() {
    let xml = r#"<fcpxml version="1.11"><resources>
      <format id="f" frameDuration="1/30s" width="1920" height="1080"/>
      <asset id="a" name="Slide A" start="0s" duration="0s" hasVideo="1" format="f">
        <media-rep kind="original-media" src="file:///Missing/slide%20A.jpg"/>
      </asset>
      <asset id="b" name="Slide B" start="0s" duration="0s" hasVideo="1" format="f">
        <media-rep kind="original-media" src="slide-b.jpg"/>
      </asset>
    </resources><project name="Slideshow"><sequence format="f" tcStart="0s"><spine>
      <video ref="a" name="First slide" offset="0s" start="3600s" duration="10s">
        <marker start="3601s" duration="1/30s" value="Slide marker"/>
      </video>
      <transition name="Cross Dissolve" offset="19/2s" duration="1s"/>
      <video ref="b" name="Second slide" offset="10s" start="3600s" duration="10s"/>
    </spine></sequence></project></fcpxml>"#;
    let (imp, report) = import(xml.as_bytes(), Format::Fcpxml, Some("/Slides")).unwrap();
    assert!(!report.has_warnings(), "{report}");
    let p = &imp.project;
    let seq = p.sequence(only_seq(&imp)).unwrap();
    let rate = FrameRate::FPS_30;
    let clips = &seq.video_tracks[0].items;
    assert_eq!(clips.len(), 2);
    for (i, clip) in clips.iter().enumerate() {
        assert_eq!((clip.start, clip.duration, clip.source_in), (rate.tick_of(i as i64 * 300), rate.tick_of(300), rate.tick_of(108_000)));
        assert!(clip.link.is_none());
        assert!(matches!(p.item(clip.item).unwrap().kind, ItemKind::Media(_)));
    }
    assert_eq!(media_key(p, clips[0].item), "/Missing/slide A.jpg");
    assert_eq!(media_key(p, clips[1].item), "/Slides/slide-b.jpg");
    assert!(seq.audio_tracks.iter().all(|t| t.items.is_empty()));
    let transition = &seq.video_tracks[0].transitions[0];
    assert_eq!((transition.from, transition.to), (Some(clips[0].id), Some(clips[1].id)));
    assert_eq!((transition.start, transition.duration), (rate.tick_of(285), rate.tick_of(30)));
    assert_eq!((seq.markers[0].name.as_str(), seq.markers[0].start), ("Slide marker", rate.tick_of(30)));
}

/// A video element selects only picture from an AV asset, including on connected lanes.
#[test]
fn standalone_video_uses_only_video_and_preserves_connected_placement() {
    let xml = doc().replace("<asset-clip ref=\"r2\"", "<video ref=\"r2\"");
    // The first r2 occurrence has children; the connected r2 occurrence does too.
    let xml = xml.replacen("</asset-clip>\n            <transition", "</video>\n            <transition", 1).replacen(
        "</asset-clip>\n            </asset-clip>",
        "</video>\n            </asset-clip>",
        1,
    );
    let (imp, report) = import(xml.as_bytes(), Format::Fcpxml, Some("/proj")).unwrap();
    assert!(!report.has_warnings(), "{report}");
    let seq = imp.project.sequence(only_seq(&imp)).unwrap();
    let main = &seq.video_tracks[0].items[0];
    let connected = &seq.video_tracks[1].items[0];
    assert_eq!(main.item, connected.item);
    assert_eq!(connected.start, FrameRate::FPS_23_976.tick_of(72));
    assert!(main.link.is_none() && connected.link.is_none());
    assert!(seq.audio_tracks.iter().flat_map(|t| &t.items).all(|i| i.item != main.item));
    assert_eq!(main.effect("motion").unwrap().param("scale").unwrap().value, ParamValue::Float(150.0));
    assert_eq!(connected.effect("opacity").unwrap().param("opacity").unwrap().keyframes.len(), 2);
}

/// Unsupported generators, unresolved references and alternate sources keep an actionable warning.
#[test]
fn standalone_video_invalid_sources_are_reported_without_panicking() {
    for attrs in ["", "ref=\"missing\"", "ref=\"effect\"", "ref=\"audio\"", "ref=\"picture\" srcID=\"2\""] {
        let xml = format!(
            r#"<fcpxml version="1.11"><resources>
          <effect id="effect" name="Generator" uid="example.generator"/>
          <asset id="audio" name="Audio" hasAudio="1" src="audio.wav"/>
          <asset id="picture" name="Picture" hasVideo="1" src="picture.jpg"/>
        </resources><project name="Unsupported"><sequence><spine>
          <video {attrs} name="Unsupported source" duration="1s"/>
        </spine></sequence></project></fcpxml>"#
        );
        let (imp, report) = std::panic::catch_unwind(|| import(xml.as_bytes(), Format::Fcpxml, None)).expect("bad video sources must not panic").unwrap();
        let seq = imp.project.sequence(only_seq(&imp)).unwrap();
        assert!(seq.all_tracks().all(|t| t.items.is_empty()));
        assert!(report.entries.iter().any(|e| e.message.contains("Unsupported source") && e.message.contains("skipped")), "{report}");
    }
}

fn project() -> (Project, filmcraft_project::ItemId) {
    let r = FrameRate::FPS_29_97;
    let mut p = Project::new("Lib");
    let a = media(&mut p, "/m/a.mov", true, true, r);
    let b = media(&mut p, "/m/b.mov", true, false, r);
    let mus = media(&mut p, "/m/mus.wav", false, true, r);
    let nest = sequence(&mut p, "Nest", r, false);
    clip(&mut p, nest, TrackKind::Video, 0, b, 0..60, 0);
    let s = sequence(&mut p, "Cut", r, true);
    p.sequence_mut(s).unwrap().start_timecode = 107_892;
    let v1 = clip(&mut p, s, TrackKind::Video, 0, a, 0..90, 30);
    let a1 = clip(&mut p, s, TrackKind::Audio, 0, a, 0..90, 30);
    link(&mut p, s, &[v1, a1]);
    let v2 = clip(&mut p, s, TrackKind::Video, 0, b, 90..90 + (60), 0);
    transition(&mut p, s, (TrackKind::Video, 0), "cross_dissolve", (Some(v1), Some(v2)), 80..80 + (20), TransitionAlign::CenterAtCut);
    let v3 = clip(&mut p, s, TrackKind::Video, 0, a, 200..200 + (40), 500);
    transition(&mut p, s, (TrackKind::Video, 0), "dip_to_black", (None, Some(v3)), 200..200 + (10), TransitionAlign::StartAtCut);
    transition(&mut p, s, (TrackKind::Video, 0), "dip_to_black", (Some(v3), None), 230..230 + (10), TransitionAlign::EndAtCut);
    let up = clip(&mut p, s, TrackKind::Video, 1, nest, 30..30 + (60), 0);
    clip(&mut p, s, TrackKind::Video, 2, b, 160..160 + (30), 10);
    clip(&mut p, s, TrackKind::Audio, 2, mus, 0..260, 0);
    {
        let q = p.sequence_mut(s).unwrap();
        let (_, it) = q.find_item_mut(v2).unwrap();
        it.speed = 2.0;
        let mut sc = Param::new(ParamValue::Float(100.0));
        sc.keyframes.push(Keyframe::new(r.tick_of(0), ParamValue::Float(100.0)));
        sc.keyframes.push(Keyframe::new(r.tick_of(60), ParamValue::Float(120.0)));
        it.effect_mut("motion").unwrap().params.insert("scale".into(), sc);
        it.effect_mut("motion").unwrap().params.insert("rotation".into(), Param::new(ParamValue::Float(15.0)));
        let (_, u) = q.find_item_mut(up).unwrap();
        u.enabled = false;
        u.effect_mut("opacity").unwrap().params.insert("opacity".into(), Param::new(ParamValue::Float(40.0)));
        u.markers.push(Marker {
            url: String::new(),
            author: String::new(),
            custom_color: None,
            id: MarkerId(77),
            start: r.tick_of(10),
            duration: filmcraft_time::Tick::ZERO,
            name: "in nest".into(),
            comment: String::new(),
            kind: MarkerKind::Comment,
            color: Label::Blue,
        });
        q.markers.push(Marker {
            url: String::new(),
            author: String::new(),
            custom_color: None,
            id: MarkerId(78),
            start: r.tick_of(100),
            duration: r.tick_of(5),
            name: "chapter".into(),
            comment: "c".into(),
            kind: MarkerKind::Chapter,
            color: Label::Mango,
        });
        let (_, ai) = q.find_item_mut(a1).unwrap();
        ai.effect_mut("volume").unwrap().params.insert("level".into(), Param::new(ParamValue::Float(-3.5)));
    }
    (p, s)
}

#[test]
fn roundtrip_all_versions() {
    for v in [FcpxmlVersion::V1_9, FcpxmlVersion::V1_10, FcpxmlVersion::V1_11] {
        let (p, s) = project();
        let o = ExportOptions { fcpxml_version: v, ..Default::default() };
        let (imp, text, rep) = roundtrip(&p, s, Format::Fcpxml, &o);
        assert!(text.contains(&format!("<fcpxml version=\"{}\">", v.as_str())));
        assert!(text.contains("tcFormat=\"DF\""));
        assert!(!rep.has_warnings(), "{rep}");
        let si = only_seq(&imp);
        let q = &imp.project;
        for kind in [TrackKind::Video, TrackKind::Audio] {
            assert_eq!(structure(q, si, kind), structure(&p, s, kind), "{text}");
        }
        assert_eq!(links(q, si), links(&p, s));
        let qs = q.sequence(si).unwrap();
        let ps = p.sequence(s).unwrap();
        assert_eq!(qs.start_timecode, 107_892);
        assert_eq!(
            qs.markers.iter().map(|m| (&m.name, m.start, m.duration, m.kind)).collect::<Vec<_>>(),
            ps.markers.iter().map(|m| (&m.name, m.start, m.duration, m.kind)).collect::<Vec<_>>()
        );
        let pv = &ps.video_tracks[0].items[1];
        let qv = &qs.video_tracks[0].items[1];
        assert_eq!(qv.effect("motion").unwrap().param("scale"), pv.effect("motion").unwrap().param("scale"), "{text}");
        assert_eq!(qv.effect("motion").unwrap().param("rotation").unwrap().value, ParamValue::Float(15.0));
        let up = &qs.video_tracks[1].items[0];
        assert_eq!(up.effect("opacity").unwrap().param("opacity").unwrap().value, ParamValue::Float(40.0));
        assert_eq!(up.markers.iter().map(|m| (&m.name, m.start)).collect::<Vec<_>>(), vec![(&"in nest".to_string(), FrameRate::FPS_29_97.tick_of(10))]);
        let lvl = qs.audio_tracks[0].items[0].effect("volume").unwrap().param("level").unwrap().value.as_f64().unwrap();
        assert!((lvl + 3.5).abs() < 1e-9);
    }
}

#[derive(Clone, Debug)]
struct G {
    track: usize,
    gap: i64,
    dur: i64,
    media: usize,
    src: i64,
    speed: u8,
    enabled: bool,
    tr: u8,
    tr_len: i64,
    audio: u8,
}

fn gen_clip() -> impl Strategy<Value = G> {
    (0usize..3, 0i64..3, 20i64..150, 0usize..3, 0i64..2000, 0u8..5, prop::bool::weighted(0.9), 0u8..6, 1i64..9, 0u8..3).prop_map(
        |(track, gap, dur, media, src, speed, enabled, tr, tr_len, audio)| G { track, gap: gap * 5, dur, media, src, speed, enabled, tr, tr_len, audio },
    )
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]
    #[test]
    fn fcpxml_roundtrip(clips in prop::collection::vec(gen_clip(), 1..20), ri in 0usize..5) {
        let rate = [FrameRate::FPS_23_976, FrameRate::FPS_25, FrameRate::FPS_29_97, FrameRate::FPS_59_94, FrameRate::FPS_24][ri];
        let mut p = Project::new("P");
        let ms = [media(&mut p, "/x/one.mov", true, true, rate), media(&mut p, "/x/two.mov", true, true, rate), media(&mut p, "/y/three four.mxf", true, true, rate)];
        let wav = media(&mut p, "/y/vo.wav", false, true, rate);
        let s = sequence(&mut p, "S", rate, false);
        let mut ends = [0i64; 3];
        let mut prev: [Option<filmcraft_project::ClipId>; 3] = [None; 3];
        let mut aends = [0i64; 3];
        for g in &clips {
            let t = ends[g.track] + g.gap;
            let v = clip(&mut p, s, TrackKind::Video, g.track, ms[g.media], t..t + (g.dur), g.src);
            {
                let q = p.sequence_mut(s).unwrap();
                let (_, it) = q.find_item_mut(v).unwrap();
                it.enabled = g.enabled;
                match g.speed {
                    1 => it.speed = 2.0,
                    2 => it.speed = 0.5,
                    3 => it.reverse = true,
                    _ => {}
                }
            }
            let d = g.tr_len;
            let adjacent = g.gap == 0 && prev[g.track].is_some();
            if g.track == 0 {
                match g.tr {
                    0 if adjacent && d >= 2 => transition(&mut p, s, (TrackKind::Video, 0), "cross_dissolve", (prev[0], Some(v)), t - d / 2..t - d / 2 + (d), TransitionAlign::CenterAtCut),
                    1 if adjacent => transition(&mut p, s, (TrackKind::Video, 0), "dip_to_white", (prev[0], Some(v)), t..t + (d), TransitionAlign::StartAtCut),
                    2 if adjacent => transition(&mut p, s, (TrackKind::Video, 0), "push", (prev[0], Some(v)), t - d..t - d + (d), TransitionAlign::EndAtCut),
                    3 if !adjacent => transition(&mut p, s, (TrackKind::Video, 0), "cross_dissolve", (None, Some(v)), t..t + (d), TransitionAlign::StartAtCut),
                    _ => {}
                }
            }
            if aends[g.track] <= t {
                match g.audio {
                    // linked, same-numbered audio track, identical timing
                    1 => {
                        let a = clip(&mut p, s, TrackKind::Audio, g.track, ms[g.media], t..t + (g.dur), g.src);
                        {
                            let q = p.sequence_mut(s).unwrap();
                            let (sp, rv, en) = { let (_, it) = q.find_item(v).unwrap(); (it.speed, it.reverse, it.enabled) };
                            let (_, ai) = q.find_item_mut(a).unwrap();
                            ai.speed = sp;
                            ai.reverse = rv;
                            ai.enabled = en;
                        }
                        link(&mut p, s, &[v, a]);
                        aends[g.track] = t + g.dur;
                    }
                    // independent audio-only clip
                    2 => {
                        clip(&mut p, s, TrackKind::Audio, g.track, wav, t..t + (g.dur), g.src);
                        aends[g.track] = t + g.dur;
                    }
                    _ => {}
                }
            }
            ends[g.track] = t + g.dur;
            prev[g.track] = Some(v);
        }
        let (imp, text, _) = roundtrip(&p, s, Format::Fcpxml, &ExportOptions::default());
        let si = only_seq(&imp);
        prop_assert_eq!(structure(&imp.project, si, TrackKind::Video), structure(&p, s, TrackKind::Video), "{}", text);
        prop_assert_eq!(structure(&imp.project, si, TrackKind::Audio), structure(&p, s, TrackKind::Audio), "{}", text);
        prop_assert_eq!(links(&imp.project, si), links(&p, s));
    }
}

/// #2195: a relative `src` is a URL like an absolute one: `boats%20b.mov` is the file `boats b.mov`.
#[test]
fn relative_media_urls_are_percent_decoded() {
    let d = doc().replace(r#"src="boats.mov""#, r#"src="media/boats%20b.mov""#);
    let (imp, _) = import(d.as_bytes(), Format::Fcpxml, Some("/proj")).unwrap();
    let p = &imp.project;
    let boats = &p.sequence(only_seq(&imp)).unwrap().video_tracks[0].items[1];
    assert_eq!(media_key(p, boats.item), "/proj/media/boats b.mov");
}

/// #2786: a clip placed past the supported time range (about 105 days) was imported as is, and the
/// project saved after the import failed its load-time bounds check: it no longer opened. The clip
/// (with the clip connected to it and the dissolve into it) is left out, with a warning.
#[test]
fn clips_past_the_supported_time_range_are_left_out() {
    let t72 = ft(86_400 + 72);
    let d = doc().replacen(&format!("offset=\"{t72}\""), "offset=\"10000000s\"", 1);
    assert_ne!(d, doc(), "the clip offset was replaced");
    let (imp, rep) = import(d.as_bytes(), Format::Fcpxml, Some("/proj")).unwrap();
    let s = imp.project.sequence(only_seq(&imp)).unwrap();
    assert_eq!(s.check_bounds(), Ok(()));
    let names: Vec<&str> = s.all_tracks().flat_map(|t| t.items.iter().map(|c| c.name.as_str())).collect();
    assert!(!names.contains(&"Boats") && !names.contains(&"Pier Insert") && names.contains(&"Pier"), "{names:?}");
    assert!(s.video_tracks[0].transitions.is_empty());
    assert!(rep.mentions("beyond the supported time range"), "{rep}");
}
