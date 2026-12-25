//! Interchange imports and the "auto" (NaN) point defaults of the effects they add: the points
//! are resolved as placing a clip resolves them, the anchor once the media's real size is known,
//! and a project saved after an import opens again. Also how the media they name are linked.

use filmcraft_geom::Vec2;
use filmcraft_media::DemoScene;
use filmcraft_project::{ItemId, ParamValue, Project, TrackItem};
use filmcraft_time::Tick;
use serde_json::json;

use crate::Session;
use crate::media_test_util::{make_movie, tmp_dir};

const RATE: &str = "<rate><timebase>24</timebase><ntsc>FALSE</ntsc></rate>";

/// A 1920×1080 FCP7 XML sequence with one clip of `media/shot.mov` (declared 3840×2160) whose
/// Basic Motion filter sets only `scale`.
fn xml_with_a_scale_only_motion_filter() -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE xmeml>
<xmeml version="4">
  <sequence id="sequence-1">
    <name>Cut</name>
    <duration>24</duration>
    {RATE}
    <media>
      <video>
        <format><samplecharacteristics>{RATE}<width>1920</width><height>1080</height></samplecharacteristics></format>
        <track>
          <clipitem id="clipitem-1">
            <name>shot</name>
            {RATE}
            <start>0</start><end>24</end><in>0</in><out>24</out>
            <file id="file-1">
              <name>shot.mov</name>
              <pathurl>media/shot.mov</pathurl>
              {RATE}
              <duration>24</duration>
              <media><video><samplecharacteristics><width>3840</width><height>2160</height></samplecharacteristics></video></media>
            </file>
            <filter><effect>
              <name>Basic Motion</name><effectid>basic</effectid><effectcategory>motion</effectcategory><effecttype>motion</effecttype><mediatype>video</mediatype>
              <parameter><parameterid>scale</parameterid><name>Scale</name><value>50</value></parameter>
            </effect></filter>
          </clipitem>
        </track>
      </video>
    </media>
  </sequence>
</xmeml>
"#
    )
}

fn first_clip(s: &Session, seq: ItemId) -> TrackItem {
    s.project.sequence(seq).unwrap().video_tracks[0].items[0].clone()
}

fn motion_point(c: &TrackItem, k: &str) -> Vec2 {
    c.effect("motion").unwrap().vec2_at(k, Tick::ZERO)
}

/// Every effect point parameter of every clip that is still "auto".
fn auto_points(p: &Project) -> Vec<String> {
    let mut out = Vec::new();
    for q in p.sequences().filter_map(|i| i.as_sequence()) {
        for c in q.all_tracks().flat_map(|t| &t.items) {
            for e in &c.effects {
                for (k, v) in &e.params {
                    if matches!(&v.value, ParamValue::Vec2(v) if v.x.is_nan() || v.y.is_nan()) {
                        out.push(format!("{}.{k}", e.effect));
                    }
                }
            }
        }
    }
    out
}

fn import(s: &mut Session, doc: &std::path::Path) -> (serde_json::Value, ItemId) {
    let r = s.execute("file.import", json!({"paths": [doc.to_string_lossy()]})).unwrap();
    let seq = ItemId(r["sequences"][0].as_u64().unwrap_or_else(|| panic!("no sequence in {r}")));
    (r["documents"][0].clone(), seq)
}

/// A project saved after such an import held `null` points and could not be opened again
/// ("project file is damaged: invalid type: null, expected f64").
#[test]
fn a_project_saved_after_an_interchange_import_opens_again() {
    let d = tmp_dir("ix-auto-offline");
    let doc = d.join("cut.xml");
    std::fs::write(&doc, xml_with_a_scale_only_motion_filter()).unwrap();
    let mut s = Session::default();
    let before = s.project.clone();
    // the media file is not there: its real size is not known
    let (r, seq) = import(&mut s, &doc);
    assert_eq!((r["linkedMedia"].as_u64(), r["offlineMedia"].as_array().map(Vec::len)), (Some(0), Some(1)), "{r}");
    let clip = first_clip(&s, seq);
    assert_eq!(clip.effect("motion").unwrap().f64_at("scale", Tick::ZERO), 50.0);
    assert_eq!(motion_point(&clip, "position"), Vec2::new(960.0, 540.0), "the frame centre, as placing a clip resolves it");
    assert!(motion_point(&clip, "anchor").x.is_nan(), "the anchor waits for the media's real size");
    assert_eq!(auto_points(&s.project), ["motion.anchor"]);
    // the saved file opens again and holds the same project (NaN != NaN, so compare what is written)
    let path = d.join("p.fcproj").to_string_lossy().to_string();
    s.execute("file.saveAs", json!({"path": path})).unwrap();
    let mut t = Session::default();
    t.execute("file.open", json!({"path": path})).unwrap();
    assert_eq!(filmcraft_format::encode(&t.project, false), filmcraft_format::encode(&s.project, false));
    assert_eq!(auto_points(&t.project), ["motion.anchor"]);
    assert_eq!(motion_point(&first_clip(&t, seq), "position"), Vec2::new(960.0, 540.0));
    // without a link step the import is one undo step
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(*s.project, *before);
    s.execute("edit.redo", json!({})).unwrap();
    assert_eq!(auto_points(&s.project), ["motion.anchor"]);
    let _ = std::fs::remove_dir_all(&d);
}

/// The anchor is centred in the file's real picture, not in the size the document declares
/// (3840×2160 here) or the sequence's.
#[test]
fn a_linked_clip_gets_its_anchor_from_the_real_size_of_the_media() {
    let d = tmp_dir("ix-auto-linked");
    std::fs::create_dir_all(d.join("media")).unwrap();
    make_movie(&d.join("media/shot.mov"), DemoScene::OceanSunset, 320, 180, 24);
    let doc = d.join("cut.xml");
    std::fs::write(&doc, xml_with_a_scale_only_motion_filter()).unwrap();
    let mut s = Session::default();
    let before = s.project.clone();
    let (r, seq) = import(&mut s, &doc);
    assert_eq!(r["linkedMedia"], 1, "{r}");
    let clip = first_clip(&s, seq);
    assert_eq!(s.project.source_size(clip.item), Some((320, 180)));
    assert_eq!((motion_point(&clip, "position"), motion_point(&clip, "anchor")), (Vec2::new(960.0, 540.0), Vec2::new(160.0, 90.0)));
    assert_eq!(auto_points(&s.project), Vec::<String>::new());
    // nothing is NaN, so the reopened project is equal
    let path = d.join("p.fcproj").to_string_lossy().to_string();
    s.execute("file.saveAs", json!({"path": path})).unwrap();
    let mut t = Session::default();
    t.execute("file.open", json!({"path": path})).unwrap();
    assert_eq!(*t.project, *s.project);
    // one undo step takes the import back with the real size and the anchor it gave its clip
    let linked = s.project.clone();
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(*s.project, *before);
    s.execute("edit.redo", json!({})).unwrap();
    assert_eq!(*s.project, *linked);
    let _ = std::fs::remove_dir_all(&d);
}

/// A document is one undo step however many media files it links. With a step per file, one that
/// links more files than the history holds could not be undone, and it pushed out earlier edits.
#[test]
fn an_import_that_links_more_files_than_the_history_holds_is_one_undo_step() {
    let d = tmp_dir("ix-undo");
    let mut edl = String::from("TITLE: Cut\nFCM: NON-DROP FRAME\n\n");
    for n in 1..=5 {
        // shot5.mov is missing
        if n < 5 {
            make_movie(&d.join(format!("shot{n}.mov")), DemoScene::OceanSunset, 64, 36, 24);
        }
        edl += &format!("{n:03}  AX       V     C        00:00:00:00 00:00:01:00 01:00:0{}:00 01:00:0{n}:00\n", n - 1);
        edl += &format!("* FROM CLIP NAME: shot{n}.mov\n* SOURCE FILE: shot{n}.mov\n");
    }
    let doc = d.join("cut.edl");
    std::fs::write(&doc, edl).unwrap();
    let mut s = Session::default();
    s.history.limit = 3;
    s.execute("file.newBin", json!({"name": "Mine"})).unwrap();
    let before = s.project.clone();
    let (r, seq) = import(&mut s, &doc);
    assert_eq!((r["linkedMedia"].as_u64(), r["offlineMedia"].as_array().map(Vec::len)), (Some(4), Some(1)), "{r}");
    let imported = s.project.clone();

    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(*s.project, *before, "one undo takes the import back");
    s.execute("edit.redo", json!({})).unwrap();
    // the missing shot's anchor is still "auto" (NaN != NaN, so compare what is written)
    assert_eq!(filmcraft_format::encode(&s.project, false), filmcraft_format::encode(&imported, false), "one redo brings it back");
    let clips: Vec<ItemId> = s.project.sequence(seq).unwrap().video_tracks[0].items.iter().map(|c| c.item).collect();
    for (n, &item) in (1..).zip(&clips) {
        s.media.source_for(&s.project, item, &*s.services);
        assert_eq!(s.media.offline_status(item).is_none(), n < 5, "shot{n}.mov plays after the redo unless it is missing");
    }
    assert_eq!(clips.len(), 5);

    s.execute("edit.undo", json!({})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    assert!(s.project.root.children.is_empty(), "the edit made before the import can still be undone");
    let _ = std::fs::remove_dir_all(&d);
}

/// An EDL says nothing about the picture: the importer assumes the sequence size for the media
/// until the file is probed. A clip smaller than the sequence must still be centred.
#[test]
fn an_edl_clip_is_centred_in_its_real_size_not_the_assumed_sequence_size() {
    let d = tmp_dir("ix-auto-edl");
    make_movie(&d.join("shot.mov"), DemoScene::OceanSunset, 320, 180, 24);
    let doc = d.join("cut.edl");
    let edl = "TITLE: Cut\nFCM: NON-DROP FRAME\n\n001  AX       V     C        00:00:00:00 00:00:01:00 01:00:00:00 01:00:01:00\n* FROM CLIP NAME: shot.mov\n* SOURCE FILE: shot.mov\n";
    std::fs::write(&doc, edl).unwrap();
    let mut s = Session::default();
    let (r, seq) = import(&mut s, &doc);
    assert_eq!(r["linkedMedia"], 1, "{r}");
    let st = s.project.sequence(seq).unwrap().settings.clone();
    assert_ne!((st.width, st.height), (320, 180), "the media is not the size of the sequence");
    let clip = first_clip(&s, seq);
    assert_eq!(motion_point(&clip, "position"), Vec2::new(st.width as f64 / 2.0, st.height as f64 / 2.0));
    assert_eq!(motion_point(&clip, "anchor"), Vec2::new(160.0, 90.0), "the centre of the 320×180 picture");
    assert_eq!(auto_points(&s.project), Vec::<String>::new());
    let _ = std::fs::remove_dir_all(&d);
}

/// Imported with the media missing, saved, reopened, and only then linked: Link Media gives the
/// item its real size, and the anchors that waited for it become numbers.
#[test]
fn relinking_later_resolves_the_anchor_that_waited_for_the_real_size() {
    let d = tmp_dir("ix-auto-relink");
    let doc = d.join("cut.xml");
    std::fs::write(&doc, xml_with_a_scale_only_motion_filter()).unwrap();
    let mut s = Session::default();
    let (_, seq) = import(&mut s, &doc);
    let path = d.join("p.fcproj").to_string_lossy().to_string();
    s.execute("file.saveAs", json!({"path": path})).unwrap();
    let mut t = Session::default();
    t.execute("file.open", json!({"path": path})).unwrap();
    let clip = first_clip(&t, seq);
    assert!(motion_point(&clip, "anchor").x.is_nan(), "still auto after the reopen");
    // the file turns up in another folder, smaller than the document said
    std::fs::create_dir_all(d.join("found")).unwrap();
    let found = d.join("found/shot.mov");
    make_movie(&found, DemoScene::OceanSunset, 320, 180, 24);
    let waiting = t.project.clone();
    let r = t.execute("media.relink", json!({"item": clip.item.0, "path": found.to_string_lossy(), "force": true})).unwrap();
    assert_eq!(r["relinked"].as_array().map(Vec::len), Some(1), "{r}");
    let clip = first_clip(&t, seq);
    assert_eq!(t.project.source_size(clip.item), Some((320, 180)));
    assert_eq!((motion_point(&clip, "position"), motion_point(&clip, "anchor")), (Vec2::new(960.0, 540.0), Vec2::new(160.0, 90.0)));
    assert_eq!(auto_points(&t.project), Vec::<String>::new());
    // one undo step takes the link and the anchor back together
    let linked = t.project.clone();
    t.execute("edit.undo", json!({})).unwrap();
    assert_eq!(filmcraft_format::encode(&t.project, false), filmcraft_format::encode(&waiting, false));
    assert_eq!(auto_points(&t.project), ["motion.anchor"]);
    t.execute("edit.redo", json!({})).unwrap();
    assert_eq!(*t.project, *linked);
    // an anchor that is already a number keeps its spot in the picture on a later relink to
    // another size: the centre of 320×180 is the centre of 160×90
    std::fs::create_dir_all(d.join("other")).unwrap();
    let other = d.join("other/shot.mov");
    make_movie(&other, DemoScene::OceanSunset, 160, 90, 24);
    t.execute("media.relink", json!({"item": clip.item.0, "path": other.to_string_lossy(), "force": true})).unwrap();
    assert_eq!(motion_point(&first_clip(&t, seq), "anchor"), Vec2::new(80.0, 45.0));
    let _ = std::fs::remove_dir_all(&d);
}

/// Relinking centres the anchors that waited for the media and nothing else: a point measured in
/// the frame that a saved project still holds as "auto" renders where it always did, even where a
/// new instance of its effect now starts somewhere else, on the relinked media's clips and on the
/// clips of other media alike.
#[test]
fn relinking_leaves_the_auto_points_measured_in_the_frame() {
    let d = tmp_dir("ix-auto-relink-frame");
    let doc = d.join("cut.xml");
    std::fs::write(&doc, xml_with_a_scale_only_motion_filter()).unwrap();
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let demo_seq = s.state.active_sequence.unwrap();
    let other = first_clip(&s, demo_seq);
    // the clip of the missing media, its anchor waiting for the real size
    let (_, seq) = import(&mut s, &doc);
    let missing = first_clip(&s, seq);
    assert!(motion_point(&missing, "anchor").x.is_nan());
    assert_ne!(other.item, missing.item);
    // both clips carry effects saved with their points still "auto", and one point set by hand
    let saved = |explicit: Vec2| {
        let mut fx: Vec<_> = ["lens_flare", "four_color_gradient", "simple_text"].map(|id| filmcraft_project::find_effect(id).unwrap().instance()).into();
        fx[1].params.get_mut("p2").unwrap().value = ParamValue::Vec2(explicit);
        fx
    };
    let explicit = Vec2::new(12.0, 34.0);
    let clips = [(demo_seq, other.id), (seq, missing.id)];
    for (sq, clip) in clips {
        let it = std::sync::Arc::make_mut(&mut s.project).sequence_mut(sq).unwrap().find_item_mut(clip).unwrap().1;
        it.effects.extend(saved(explicit));
    }
    let effects = |s: &Session, (sq, clip): (ItemId, filmcraft_project::ClipId)| s.project.sequence(sq).unwrap().find_item(clip).unwrap().1.effects.clone();
    let other_before = effects(&s, clips[0]);
    std::fs::create_dir_all(d.join("found")).unwrap();
    let found = d.join("found/shot.mov");
    make_movie(&found, DemoScene::OceanSunset, 320, 180, 24);
    let r = s.execute("media.relink", json!({"item": missing.item.0, "path": found.to_string_lossy(), "force": true})).unwrap();
    assert_eq!(r["relinked"].as_array().map(Vec::len), Some(1), "{r}");
    assert!(!motion_point(&first_clip(&s, seq), "anchor").x.is_nan(), "the anchor that waited for the media is centred in it");
    for clip in clips {
        let fx = effects(&s, clip);
        let point = |effect: &str, k: &str| fx.iter().find(|e| e.effect == effect).unwrap().vec2_at(k, Tick::ZERO);
        for (effect, k) in [("lens_flare", "center"), ("four_color_gradient", "p1"), ("simple_text", "position")] {
            let v = point(effect, k);
            assert!(v.x.is_nan() && v.y.is_nan(), "{effect}.{k} stays auto, got {v:?}");
        }
        assert_eq!(point("four_color_gradient", "p2"), explicit, "a point set by hand is kept");
    }
    assert_eq!(effects(&s, clips[0]), other_before, "the clip of other media is not touched");
    let _ = std::fs::remove_dir_all(&d);
}

/// Linking the media an interchange document names opens each file through the host's reader, as
/// a direct import does, instead of reading it whole into memory (#461: minutes for 4K files).
#[cfg(any(unix, windows))]
#[test]
fn an_interchange_import_links_media_without_reading_the_files_whole() {
    /// The desktop filesystem, except that reading a media file whole fails.
    struct NoWholeMediaReads;
    impl crate::Services for NoWholeMediaReads {
        fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
            if path.ends_with(".mov") {
                return Err(std::io::Error::other(format!("{path}: read whole")));
            }
            crate::FsServices.read_file(path)
        }
        fn write_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
            crate::FsServices.write_file(path, data)
        }
        fn file_size(&self, path: &str) -> std::io::Result<u64> {
            crate::FsServices.file_size(path)
        }
        fn read_range(&self, path: &str, offset: u64, len: usize) -> std::io::Result<Vec<u8>> {
            crate::FsServices.read_range(path, offset, len)
        }
        fn reader(&self, path: &str) -> Option<std::io::Result<filmcraft_media::SharedReader>> {
            crate::FsServices.reader(path)
        }
    }
    let d = tmp_dir("ix-streamed-link");
    std::fs::create_dir_all(d.join("media")).unwrap();
    make_movie(&d.join("media/shot.mov"), DemoScene::OceanSunset, 320, 180, 24);
    let doc = d.join("cut.xml");
    std::fs::write(&doc, xml_with_a_scale_only_motion_filter()).unwrap();
    let mut s = Session::new(std::sync::Arc::new(NoWholeMediaReads));
    let (r, seq) = import(&mut s, &doc);
    assert_eq!(r["linkedMedia"], 1, "{r}");
    let clip = first_clip(&s, seq);
    assert_eq!(s.project.source_size(clip.item), Some((320, 180)), "the file's real size, from its index");
    let _ = std::fs::remove_dir_all(&d);
}

/// A Final Cut slideshow remains editable offline, survives saving, and renders after relinking.
#[test]
fn fcpxml_video_still_can_be_relinked_after_save_and_reopen() {
    let d = tmp_dir("fcpxml-video-still");
    let doc = d.join("slides.fcpxml");
    let xml = r#"<fcpxml version="1.11"><resources>
      <format id="f" frameDuration="1/30s" width="16" height="16"/>
      <asset id="a" name="Slide" start="0s" duration="0s" hasVideo="1" format="f">
        <media-rep kind="original-media" src="slide.png"/>
      </asset>
    </resources><project name="Slides"><sequence format="f" tcStart="0s"><spine>
      <video ref="a" name="Slide" offset="0s" start="3600s" duration="10s"/>
    </spine></sequence></project></fcpxml>"#;
    std::fs::write(&doc, xml).unwrap();
    let mut s = Session::default();
    let before = filmcraft_format::encode(&s.project, false);
    let (report, seq) = import(&mut s, &doc);
    assert_eq!(report["linkedMedia"], 0);
    assert_eq!(report["offlineMedia"].as_array().unwrap().len(), 1, "{report}");
    let clip = first_clip(&s, seq);
    assert_eq!(clip.duration, Tick::from_seconds_f64(10.0));
    let missing = s.execute("media.linkMedia", json!({})).unwrap();
    assert_eq!(missing["missing"].as_array().unwrap().len(), 1, "the slideshow must expose a relinkable media item: {missing}");
    assert_eq!(missing["missing"][0]["status"], "missing");
    assert_eq!(missing["missing"][0]["item"], clip.item.0);
    let imported = filmcraft_format::encode(&s.project, false);
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(filmcraft_format::encode(&s.project, false), before);
    s.execute("edit.redo", json!({})).unwrap();
    assert_eq!(filmcraft_format::encode(&s.project, false), imported);

    let saved = d.join("slides.fcproj");
    s.execute("file.saveAs", json!({"path": saved.to_string_lossy()})).unwrap();
    let mut reopened = Session::default();
    reopened.execute("file.open", json!({"path": saved.to_string_lossy()})).unwrap();
    assert_eq!(first_clip(&reopened, seq).item, clip.item);
    let waiting = filmcraft_format::encode(&reopened.project, false);
    let image = d.join("found.png");
    image::RgbaImage::from_pixel(16, 16, image::Rgba([255, 0, 0, 255])).save(&image).unwrap();
    let linked = reopened.execute("media.relink", json!({"item": clip.item.0, "path": image.to_string_lossy(), "force": true})).unwrap();
    assert_eq!(linked["relinked"].as_array().unwrap().len(), 1, "{linked}");
    let media = reopened.project.item(clip.item).unwrap().as_media().unwrap();
    assert!(!media.offline);
    assert_eq!(media.info.kind, filmcraft_media::MediaKind::Still);
    assert_eq!(first_clip(&reopened, seq).source_in, clip.source_in);
    let after_link = filmcraft_format::encode(&reopened.project, false);
    reopened.execute("edit.undo", json!({})).unwrap();
    assert_eq!(filmcraft_format::encode(&reopened.project, false), waiting);
    reopened.execute("edit.redo", json!({})).unwrap();
    assert_eq!(filmcraft_format::encode(&reopened.project, false), after_link);
    for frame in [0, 150, 299] {
        let (w, h, rgba) = crate::media_test_util::frame_rgba(&mut reopened, frame, 1.0);
        assert_eq!((w, h), (16, 16));
        assert!(rgba.as_chunks::<4>().0.iter().all(|p| *p == [255, 0, 0, 255]), "the relinked still must render for the whole clip");
    }

    // When the original path exists, normal import links it without a separate relink step.
    std::fs::copy(&image, d.join("slide.png")).unwrap();
    let mut online = Session::default();
    let (report, online_seq) = import(&mut online, &doc);
    assert_eq!(report["linkedMedia"], 1, "{report}");
    assert!(report["offlineMedia"].as_array().unwrap().is_empty());
    assert_eq!(first_clip(&online, online_seq).duration, clip.duration);
    assert_eq!(crate::media_test_util::frame_rgba(&mut online, 150, 1.0), crate::media_test_util::frame_rgba(&mut reopened, 150, 1.0));
    let _ = std::fs::remove_dir_all(d);
}

/// The project saved after importing `doc`, opened again, with the import's report and its first
/// video clip.
fn saved_and_opened_again(dir: &std::path::Path, name: &str, doc: &str) -> (serde_json::Value, TrackItem) {
    let file = dir.join(name);
    std::fs::write(&file, doc).unwrap();
    let mut s = Session::default();
    let (r, seq) = import(&mut s, &file);
    let path = dir.join("p.fcproj").to_string_lossy().to_string();
    s.execute("file.saveAs", json!({"path": path})).unwrap();
    let mut t = Session::default();
    t.execute("file.open", json!({"path": path})).unwrap_or_else(|e| panic!("the project saved after importing {name} doesn't open: {e}\n{doc}"));
    assert_eq!(filmcraft_format::encode(&t.project, false), filmcraft_format::encode(&s.project, false));
    (r["report"].clone(), first_clip(&t, seq))
}

fn says_not_finite(report: &serde_json::Value) -> bool {
    report.to_string().contains("not finite numbers")
}

/// JSON has no NaN and no infinity, so a number a document gives as one was saved as `null`: the
/// project and every auto-save after the import could not be opened again.
#[test]
fn a_project_saved_after_importing_numbers_that_are_not_finite_opens_again() {
    let d = tmp_dir("ix-not-finite");
    let xml = xml_with_a_scale_only_motion_filter();
    let scale = |clip: &TrackItem| clip.effect("motion").unwrap().f64_at("scale", Tick::ZERO);
    for bad in ["NaN", "inf", "-infinity", "1e999"] {
        let (report, clip) = saved_and_opened_again(&d, "cut.xml", &xml.replace("<value>50</value>", &format!("<value>{bad}</value>")));
        assert_eq!(scale(&clip), 100.0, "{bad}: the parameter's default");
        assert!(says_not_finite(&report), "{bad}: {report}");
    }

    // of an animated parameter only the keyframe goes
    let keyframes = "<value>NaN</value><keyframe><when>0</when><value>NaN</value></keyframe><keyframe><when>12</when><value>80</value></keyframe>";
    let (report, clip) = saved_and_opened_again(&d, "cut.xml", &xml.replace("<value>50</value>", keyframes));
    let p = clip.effect("motion").unwrap().param("scale").unwrap();
    assert_eq!((p.keyframes.len(), p.value.as_f64()), (1, Some(80.0)));
    assert!(says_not_finite(&report), "{report}");

    // a document of finite numbers comes in as it is
    let (report, clip) = saved_and_opened_again(&d, "cut.xml", &xml);
    assert_eq!(scale(&clip), 50.0);
    assert!(!says_not_finite(&report), "{report}");

    let fcpxml = |adjust: &str| {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE fcpxml>
<fcpxml version="1.9">
  <resources>
    <format id="r1" frameDuration="1/24s" width="1920" height="1080"/>
    <asset id="r2" name="shot" start="0s" duration="1s" hasVideo="1" format="r1"><media-rep kind="original-media" src="file:///nowhere/shot.mov"/></asset>
  </resources>
  <library><event><project name="Cut"><sequence format="r1" duration="1s"><spine>
    <asset-clip ref="r2" name="shot" offset="0s" start="0s" duration="1s">{adjust}</asset-clip>
  </spine></sequence></project></event></library>
</fcpxml>"#
        )
    };
    for (adjust, effect, param, default) in [
        (r#"<adjust-transform rotation="nan"/>"#, "motion", "rotation", 0.0),
        (r#"<adjust-transform scale="inf inf"/>"#, "motion", "scale", 100.0),
        (r#"<adjust-blend amount="NaN"/>"#, "opacity", "opacity", 100.0),
    ] {
        let (report, clip) = saved_and_opened_again(&d, "cut.fcpxml", &fcpxml(adjust));
        assert_eq!(clip.effect(effect).unwrap().f64_at(param, Tick::ZERO), default, "{adjust}");
        assert!(says_not_finite(&report), "{adjust}: {report}");
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// A colour matte is an item of its own, outside every sequence, and its channels are `f32`: a
/// number that fits an `f64` can still be infinite there.
#[test]
fn a_project_saved_after_importing_a_colour_that_is_not_finite_opens_again() {
    let d = tmp_dir("ix-colour-not-finite");
    let xml = |red: &str, alpha: &str| {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE xmeml>
<xmeml version="4"><sequence id="s"><name>Cut</name><duration>24</duration>{RATE}<media><video>
  <format><samplecharacteristics>{RATE}<width>1920</width><height>1080</height></samplecharacteristics></format>
  <track><generatoritem id="g"><name>Backdrop</name>{RATE}<start>0</start><end>24</end><in>0</in><out>24</out>
    <effect><name>Color</name><effectid>Color</effectid><effecttype>generator</effecttype>
      <parameter><parameterid>fillcolor</parameterid><value><alpha>{alpha}</alpha><red>{red}</red><green>255</green><blue>0</blue></value></parameter>
    </effect></generatoritem></track>
</video></media></sequence></xmeml>"#
        )
    };
    let otio = |reference: serde_json::Value| {
        let time = |v: i64| json!({"OTIO_SCHEMA": "RationalTime.1", "value": v, "rate": 24});
        let range = json!({"OTIO_SCHEMA": "TimeRange.1", "start_time": time(0), "duration": time(24)});
        let clip = json!({"OTIO_SCHEMA": "Clip.1", "name": "Backdrop", "source_range": range, "media_reference": reference});
        let track = json!({"OTIO_SCHEMA": "Track.1", "name": "V1", "kind": "Video", "children": [clip]});
        json!({"OTIO_SCHEMA": "Timeline.1", "name": "Cut", "tracks": {"OTIO_SCHEMA": "Stack.1", "children": [track]}}).to_string()
    };
    let matte = |color: serde_json::Value| {
        otio(json!({"OTIO_SCHEMA": "GeneratorReference.1", "name": "Backdrop", "generator_kind": "SolidColor", "parameters": {"color": color}}))
    };
    for (name, doc, color, bad) in [
        ("cut.xml", xml("NaN", "255"), [0.0, 1.0, 0.0, 1.0], true),
        ("cut.xml", xml("1e999", "inf"), [0.0, 1.0, 0.0, 1.0], true),
        ("cut.xml", xml("1e200", "255"), [0.0, 1.0, 0.0, 1.0], true),
        ("cut.xml", xml("255", "0"), [1.0, 1.0, 0.0, 0.0], false),
        ("cut.otio", matte(json!([1e39, 0.5, 0.25, -1e39])), [0.0, 0.5, 0.25, 1.0], true),
        ("cut.otio", matte(json!([2.0, 0.5, 0.25, 0.75])), [2.0, 0.5, 0.25, 0.75], false),
    ] {
        let file = d.join(name);
        std::fs::write(&file, &doc).unwrap();
        let mut s = Session::default();
        let (r, _) = import(&mut s, &file);
        let path = d.join("p.fcproj").to_string_lossy().to_string();
        s.execute("file.saveAs", json!({"path": path})).unwrap();
        let mut t = Session::default();
        t.execute("file.open", json!({"path": path})).unwrap_or_else(|e| panic!("the project saved after importing {name} doesn't open: {e}\n{doc}"));
        let colors: Vec<_> = t
            .project
            .items
            .values()
            .filter_map(|i| match &i.as_media()?.media {
                filmcraft_project::MediaRef::Generator(filmcraft_media::Generator::ColorMatte { color }) => Some(*color),
                _ => None,
            })
            .collect();
        assert_eq!(colors, [color], "{doc}");
        assert_eq!(says_not_finite(&r["report"]), bad, "{r}\n{doc}");
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// Whatever else a document brings in that a project file can't hold (here a text colour in the
/// metadata FilmCraft writes) refuses the import, before it is in the project.
#[test]
fn an_import_that_a_project_file_cannot_hold_is_refused() {
    let d = tmp_dir("ix-not-storable");
    let import_with_red = |red: f64| {
        let layer = json!({"runs": [{"start": 0, "end": 1, "fill": [red, 0.0, 0.0, 1.0]}]});
        let metadata = json!({"filmcraft": {"effects": [{"effect": "graphic.text", "enabled": true, "params": {}, "layer": layer}]}});
        let track = json!({"OTIO_SCHEMA": "Track.1", "name": "V1", "kind": "Video", "children": [], "metadata": metadata});
        let file = d.join("cut.otio");
        std::fs::write(&file, json!({"OTIO_SCHEMA": "Timeline.1", "name": "Cut", "tracks": {"OTIO_SCHEMA": "Stack.1", "children": [track]}}).to_string())
            .unwrap();
        let mut s = Session::default();
        let before = s.project.clone();
        let said = format!("{:?}", s.execute("file.import", json!({"paths": [file]})));
        let path = d.join("p.fcproj").to_string_lossy().to_string();
        s.execute("file.saveAs", json!({"path": path})).unwrap();
        Session::default().execute("file.open", json!({"path": path})).unwrap_or_else(|e| panic!("the saved project doesn't open: {e}"));
        (said, s.project.items == before.items)
    };
    let (said, unchanged) = import_with_red(1e39);
    assert!(said.contains("project file can't hold"), "{said}");
    assert!(unchanged);
    let (said, unchanged) = import_with_red(0.5);
    assert!(!said.contains("project file can't hold") && !unchanged, "{said}");
    let _ = std::fs::remove_dir_all(&d);
}

/// Missing media keeps the frame size its document gives. Opening a project refuses a size no
/// picture has, so such a size is replaced; (0, 0) says it is not known.
#[test]
fn a_project_saved_after_importing_media_of_an_impossible_size_opens_again() {
    let d = tmp_dir("ix-media-size");
    let xml = |w: &str, h: &str| {
        xml_with_a_scale_only_motion_filter()
            .replace("<width>3840</width>", &format!("<width>{w}</width>"))
            .replace("<height>2160</height>", &format!("<height>{h}</height>"))
    };
    let fcpxml = |w: &str, h: &str| {
        format!(
            r#"<fcpxml version="1.9"><resources>
<format id="r1" frameDuration="1/24s" width="1920" height="1080"/><format id="r2" frameDuration="1/24s" width="{w}" height="{h}"/>
<asset id="r3" name="shot" start="0s" duration="1s" hasVideo="1" format="r2"><media-rep kind="original-media" src="file:///nowhere/shot.mov"/></asset>
</resources><project name="Cut"><sequence format="r1" duration="1s"><spine>
<asset-clip ref="r3" offset="0s" name="shot" start="0s" duration="1s"/>
</spine></sequence></project></fcpxml>"#
        )
    };
    let mut cases = vec![("cut.xml", xml("-1", "2160"), (1920, 1080), true)];
    for (w, h, size, bad) in [
        ("0", "1080", (1920, 1080), true),
        ("100000", "1080", (1920, 1080), true),
        ("32768", "32768", (1920, 1080), true),
        ("0", "0", (0, 0), false),
        ("3840", "2160", (3840, 2160), false),
    ] {
        cases.push(("cut.xml", xml(w, h), size, bad));
        cases.push(("cut.fcpxml", fcpxml(w, h), size, bad));
    }
    for (name, doc, size, bad) in cases {
        let file = d.join(name);
        std::fs::write(&file, &doc).unwrap();
        let mut s = Session::default();
        let (r, _) = import(&mut s, &file);
        let path = d.join("p.fcproj").to_string_lossy().to_string();
        s.execute("file.saveAs", json!({"path": path})).unwrap();
        let mut t = Session::default();
        t.execute("file.open", json!({"path": path})).unwrap_or_else(|e| panic!("the project saved after importing {name} doesn't open: {e}\n{doc}"));
        let sizes: Vec<_> = t.project.items.values().filter_map(|i| i.as_media()?.info.video.as_ref().map(|v| (v.width, v.height))).collect();
        assert_eq!(sizes, [size], "{doc}");
        assert_eq!(r["report"].to_string().contains("frame size"), bad, "{r}\n{doc}");
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// The effects on a sequence's master are looked at like those on its tracks.
#[test]
fn a_master_effect_with_a_number_that_is_not_finite_is_repaired() {
    let d = tmp_dir("ix-master-not-finite");
    let file = d.join("cut.otio");
    let red = |red: f64| json!({"Color": [red, 0.0, 0.0, 1.0]});
    let import_with = |color: serde_json::Value| {
        let effect = json!({"effect": "tint", "enabled": true, "params": {"color": color}});
        let doc = json!({"OTIO_SCHEMA": "Timeline.1", "name": "Cut", "metadata": {"filmcraft": {"master_effects": [effect]}},
            "tracks": {"OTIO_SCHEMA": "Stack.1", "children": []}});
        std::fs::write(&file, doc.to_string()).unwrap();
        let mut s = Session::default();
        let (r, seq) = import(&mut s, &file);
        assert!(says_not_finite(&r["report"]), "{r}");
        (s, seq)
    };
    // an animated parameter whose own value alone is bad takes its first keyframe's, and says so too
    let (s, seq) = import_with(json!({"value": red(1e39), "keyframes": [{"time": 0, "interp": "Linear", "value": red(0.5)}]}));
    let color = s.project.sequence(seq).unwrap().master_effects[0].param("color").unwrap();
    assert_eq!((color.keyframes.len(), color.value.as_color()), (1, Some([0.5, 0.0, 0.0, 1.0])));
    let (mut s, seq) = import_with(json!({"value": red(1e39)}));
    assert_eq!(s.project.sequence(seq).unwrap().master_effects.len(), 1);
    let path = d.join("p.fcproj").to_string_lossy().to_string();
    s.execute("file.saveAs", json!({"path": path})).unwrap();
    Session::default().execute("file.open", json!({"path": path})).unwrap();
    let _ = std::fs::remove_dir_all(&d);
}
