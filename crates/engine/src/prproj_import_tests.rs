//! Premiere Pro projects through `file.import`: the user's path from the document on disk to a
//! saved FilmCraft project that opens again, with the media the project names linked.

use filmcraft_media::DemoScene;
use filmcraft_project::ItemId;
use filmcraft_time::{TICKS_PER_SECOND, Tick};
use serde_json::json;

use crate::Session;
use crate::media_test_util::{make_movie, session_with, tmp_dir};

/// Premiere's orange marker colour, stored as `0xAABBGGRR`.
const MARKER_RGB: [u8; 3] = [0xe9, 0x6f, 0x24];

/// One sequence with a linked video and audio clip of `media` (3 s to 5 s, from 1 s into the
/// media) and an orange marker at 2 s, in Premiere's uncompressed project XML. The same document
/// as craft-prproj's `linked_av_xml` mapping test (storytold/craft-libs#6573) with its media path a
/// parameter, plus a marker record in the shape of craft-prproj's `marker_fixture`.
pub(crate) fn linked_av_project(media: &str) -> String {
    let t = TICKS_PER_SECOND;
    let (start, end) = (3 * t, 5 * t);
    let [r, g, b] = MARKER_RGB.map(u32::from);
    let color = 0xff00_0000 | b << 16 | g << 8 | r;
    let marker = format!(r#"{{"DVAMarker":{{"mCuePointList":[{{"mKey":"k","mValue":"{{\"color\":{color}}}"}}],"mName":"note","mStartTime":{{"ticks":{two}}},"mType":"Comment"}}}}"#, two = 2 * t)
        .replace('"', "&quot;");
    format!(
        r#"<PremiereData>
<Sequence ObjectUID="s"><MarkerOwner><Markers ObjectRef="sm"/></MarkerOwner><Name>Example</Name><TrackGroups><TrackGroup><Second ObjectRef="vg"/></TrackGroup><TrackGroup><Second ObjectRef="ag"/></TrackGroup></TrackGroups></Sequence>
<VideoTrackGroup ObjectID="vg"><TrackGroup><FrameRate>10584000000</FrameRate><Tracks><Track ObjectURef="vt"/></Tracks></TrackGroup></VideoTrackGroup>
<AudioTrackGroup ObjectID="ag"><TrackGroup><FrameRate>5292000</FrameRate><Tracks><Track ObjectURef="at"/></Tracks></TrackGroup></AudioTrackGroup>
<VideoClipTrack ObjectUID="vt"><ClipTrack><Track><Index>0</Index></Track><ClipItems><TrackItems><TrackItem ObjectRef="v"/></TrackItems></ClipItems></ClipTrack></VideoClipTrack>
<AudioClipTrack ObjectUID="at"><ClipTrack><Track><Index>0</Index></Track><ClipItems><TrackItems><TrackItem ObjectRef="a"/></TrackItems></ClipItems></ClipTrack></AudioClipTrack>
<VideoClipTrackItem ObjectID="v"><ClipTrackItem><TrackItem><Start>{start}</Start><End>{end}</End></TrackItem><SubClip ObjectRef="sv"/></ClipTrackItem></VideoClipTrackItem>
<AudioClipTrackItem ObjectID="a"><ClipTrackItem><TrackItem><Start>{start}</Start><End>{end}</End></TrackItem><SubClip ObjectRef="sa"/></ClipTrackItem></AudioClipTrackItem>
<SubClip ObjectID="sv"><Name>example.mov</Name><Clip ObjectRef="vc"/></SubClip><SubClip ObjectID="sa"><Name>example.mov</Name><Clip ObjectRef="ac"/></SubClip>
<VideoClip ObjectID="vc"><InPoint>{t}</InPoint><OutPoint>{start}</OutPoint><PlaybackSpeed>1</PlaybackSpeed></VideoClip>
<AudioClip ObjectID="ac"><InPoint>{t}</InPoint><OutPoint>{start}</OutPoint><PlaybackSpeed>1</PlaybackSpeed></AudioClip>
<Media><Title>example.mov</Title><FilePath>{media}</FilePath></Media>
<Markers ObjectID="sm"><Markers><Marker Index="0"><Second ObjectRef="m"/></Marker></Markers></Markers>
<Marker ObjectID="m"><DVAMarker>{marker}</DVAMarker></Marker>
<Link ObjectID="link"><TrackItemGroup><TrackItems><TrackItem ObjectRef="v"/><TrackItem ObjectRef="a"/></TrackItems></TrackItemGroup></Link>
</PremiereData>"#
    )
}

#[test]
fn a_premiere_project_imports_with_its_media_linked_and_the_saved_project_opens_again() {
    let d = tmp_dir("prproj-import");
    let movie = d.join("example.mov");
    make_movie(&movie, DemoScene::OceanSunset, 64, 36, 96);
    let doc = d.join("edit.prproj");
    std::fs::write(&doc, linked_av_project(&movie.to_string_lossy())).unwrap();
    let mut s = Session::default();
    let r = s.execute("file.import", json!({"paths": [doc.to_string_lossy()]})).unwrap();
    assert_eq!(r["errors"].as_array().map(Vec::len), Some(0), "{r}");
    let report = &r["documents"][0];
    assert_eq!((report["linkedMedia"].as_u64(), report["offlineMedia"].as_array().map(Vec::len)), (Some(1), Some(0)), "{report}");
    let seq = ItemId(r["sequences"][0].as_u64().unwrap_or_else(|| panic!("no sequence in {r}")));
    let q = s.project.sequence(seq).unwrap();
    let (v, a) = (&q.video_tracks[0].items[0], &q.audio_tracks[0].items[0]);
    assert!(v.link.is_some() && v.link == a.link, "Premiere's link group stays one");
    assert_eq!(v.item, a.item, "one media item for both");
    assert_eq!((a.start, a.duration, a.source_in), (Tick(3 * TICKS_PER_SECOND), Tick(2 * TICKS_PER_SECOND), Tick(TICKS_PER_SECOND)));
    assert_eq!(q.markers.iter().map(|m| m.rgb()).collect::<Vec<_>>(), [MARKER_RGB], "the marker keeps Premiere's colour");
    // the saved file opens again and holds the same project
    let path = d.join("p.fcproj").to_string_lossy().to_string();
    s.execute("file.saveAs", json!({"path": path})).unwrap();
    let mut t = Session::default();
    t.execute("file.open", json!({"path": path})).unwrap();
    assert_eq!(filmcraft_format::encode(&t.project, false), filmcraft_format::encode(&s.project, false));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn what_a_premiere_import_could_not_read_is_in_its_report() {
    let d = tmp_dir("prproj-report");
    let doc = d.join("edit.prproj");
    let xml = linked_av_project("/nowhere/example.mov").replace("<FrameRate>10584000000</FrameRate>", "");
    std::fs::write(&doc, xml).unwrap();
    let mut s = Session::default();
    let r = s.execute("file.import", json!({"paths": [doc.to_string_lossy()]})).unwrap();
    let notes = r["documents"][0]["report"].as_array().unwrap();
    assert!(notes.iter().any(|n| n.as_str().is_some_and(|n| n.contains("frame rate"))), "{r}");
    assert_eq!(r["documents"][0]["offlineMedia"].as_array().map(Vec::len), Some(1), "{r}");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_damaged_premiere_project_is_reported_not_skipped() {
    let d = tmp_dir("prproj-damaged");
    let doc = d.join("edit.prproj");
    std::fs::write(&doc, [0x1f, 0x8b, 8, 0, 0, 0]).unwrap();
    let mut s = Session::default();
    let before = s.project.items.len();
    let r = s.execute("file.import", json!({"paths": [doc.to_string_lossy()]}));
    let errors = r.as_ref().map_or(1, |v| v["errors"].as_array().map_or(0, Vec::len));
    assert!(errors > 0, "the user is told: {r:?}");
    assert_eq!(s.project.items.len(), before, "nothing half-imported");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_premiere_project_opens_saves_in_place_and_reopens_with_linked_media() {
    let d = tmp_dir("prproj-open");
    let movie = d.join("example.mov");
    make_movie(&movie, DemoScene::OceanSunset, 64, 36, 96);
    let doc = d.join("edit.prproj");
    std::fs::write(&doc, linked_av_project(&movie.to_string_lossy())).unwrap();
    let path = doc.to_string_lossy().to_string();
    let mut s = Session::default();
    let r = s.execute("file.open", json!({"path": path})).unwrap();
    assert_eq!(r["format"], "Premiere Pro project", "{r}");
    assert_eq!(r["linkedMedia"], 1, "{r}");
    assert_eq!(r["missingMedia"], 0, "{r}");
    assert_eq!(s.path.as_deref(), Some(path.as_str()));
    assert_eq!(s.project.name, "edit");
    let seq = s.state.active_sequence.expect("active sequence");
    let q = s.project.sequence(seq).unwrap();
    assert_eq!((q.video_tracks[0].items.len(), q.audio_tracks[0].items.len()), (1, 1));
    let media_item = q.video_tracks[0].items[0].item;
    assert!(s.project.item(media_item).unwrap().as_media().unwrap().info.video.is_some(), "the media file was probed and linked");
    // Save writes the same format back to the project's path.
    let r = s.execute("file.save", json!({})).unwrap();
    assert_eq!(r["format"], "Premiere Pro project", "{r}");
    assert_eq!(&std::fs::read(&doc).unwrap()[..2], &[0x1f, 0x8b]);
    let mut t = Session::default();
    let r = t.execute("file.open", json!({"path": path})).unwrap();
    assert_eq!(r["linkedMedia"], 1, "{r}");
    assert_eq!(t.project.name, "edit");
    // An edit saved in place stays a readable Premiere project.
    t.execute("file.newBin", json!({"name": "Selects"})).unwrap();
    assert!(t.is_dirty());
    t.execute("file.save", json!({})).unwrap();
    assert!(!t.is_dirty());
    assert_eq!(&std::fs::read(&doc).unwrap()[..2], &[0x1f, 0x8b]);
    let mut u = Session::default();
    u.execute("file.open", json!({"path": path})).unwrap();
    assert!(u.project.root.children.iter().any(|c| matches!(c, filmcraft_project::BinEntry::Bin(b) if b.name == "Selects")));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn opening_a_premiere_project_with_missing_media_reports_it_and_keeps_the_item() {
    let d = tmp_dir("prproj-open-missing");
    let doc = d.join("edit.prproj");
    std::fs::write(&doc, linked_av_project("/nowhere/example.mov")).unwrap();
    let mut s = Session::default();
    let r = s.execute("file.open", json!({"path": doc.to_string_lossy()})).unwrap();
    assert_eq!(r["linkedMedia"], 0, "{r}");
    assert_eq!(r["offlineMedia"].as_array().map(Vec::len), Some(1), "{r}");
    assert_eq!(r["missingMedia"], 1, "{r}");
    assert_eq!(s.path.as_deref(), Some(doc.to_string_lossy().as_ref()));
    assert!(s.project.sequences().next().is_some());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn save_as_a_premiere_project_round_trips_a_session_with_real_media() {
    let d = tmp_dir("prproj-saveas");
    let movie = d.join("shot.mov");
    make_movie(&movie, DemoScene::OceanSunset, 64, 36, 48);
    let (mut s, _items, seq) = session_with(&[&movie]);
    let out = d.join("cut.prproj");
    let path = out.to_string_lossy().to_string();
    let r = s.execute("file.saveAs", json!({"path": path})).unwrap();
    assert_eq!(r["format"], "Premiere Pro project", "{r}");
    assert_eq!(s.project.name, "cut");
    assert!(!s.is_dirty());
    assert_eq!(s.path.as_deref(), Some(path.as_str()));
    let mut t = Session::default();
    let r = t.execute("file.open", json!({"path": path})).unwrap();
    assert_eq!(r["linkedMedia"], 1, "{r}");
    assert_eq!(r["missingMedia"], 0, "{r}");
    assert_eq!(t.project.name, "cut");
    let source = s.project.sequence(seq).unwrap();
    let opened = t.project.sequence(t.state.active_sequence.unwrap()).unwrap();
    assert_eq!(opened.settings.frame_rate, source.settings.frame_rate);
    let (a, b) = (&source.video_tracks[0].items[0], &opened.video_tracks[0].items[0]);
    assert_eq!((a.start, a.duration, a.source_in), (b.start, b.duration, b.source_in));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn selection_as_premiere_project_exports_only_the_selection() {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let main = s.state.active_sequence.unwrap();
    s.execute("project.select", json!({"items": [main.0]})).unwrap();
    let d = tmp_dir("prproj-selection");
    let path = d.join("Main Only.prproj").to_string_lossy().to_string();
    let r = s.execute("file.exportPremiereProject", json!({"path": path})).unwrap();
    assert!(r["bytes"].as_u64().unwrap() > 0, "{r}");
    assert_eq!(&std::fs::read(&path).unwrap()[..2], &[0x1f, 0x8b]);
    let mut t = Session::default();
    t.execute("file.open", json!({"path": path})).unwrap();
    assert!(t.project.sequences().any(|i| i.name == "Main Edit"));
    assert!(t.project.sequences().all(|i| i.name != "Rough Cut"));
    assert!(t.project.items.values().any(|i| i.name == "Ocean_Sunset.mp4"));
    assert!(t.project.items.values().all(|i| i.name != "Bars and Tone"));
    let _ = std::fs::remove_dir_all(&d);
}
