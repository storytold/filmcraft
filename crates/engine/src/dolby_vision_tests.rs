//! A movie's Dolby Vision configuration: one whose base layer shows on its own imports and is named
//! in the clip's information, profile 5 is refused wherever the file is taken into use and still
//! described where it is only looked at. The movies are made here with craft-media's writers;
//! nothing decodes their frames, so the samples are not real HEVC.

use std::io::Cursor;
use std::path::Path;

use filmcraft_isobmff::{
    Brand, ColorInfo, DolbyVisionConfig, FourCc, FragmentedWriter, HevcConfig, Mp4Writer, SampleEntry, TrackConfig, WriteSample, WriterOptions,
};
use filmcraft_matroska::{BlockAdditionMapping, MkvWriter, MuxOptions, TrackKind, TrackSpec};
use filmcraft_project::ItemId;
use filmcraft_render::offline::OfflineReason;
use serde_json::{Value, json};

use crate::Session;
use crate::media_test_util::tmp_dir;

/// The HEVC Main 10 configuration of every test movie's video.
fn hevc() -> HevcConfig {
    HevcConfig { general_profile_idc: 2, chroma_format_idc: 1, bit_depth_luma: 10, bit_depth_chroma: 10, length_size: 4, ..Default::default() }
}

/// A 64×36 HEVC Main 10 BT.2020 HLG sample entry of type `format` with the Dolby Vision
/// configuration `dv`, as an iPhone writes it.
fn hevc_entry(format: &[u8; 4], dv: Option<DolbyVisionConfig>) -> SampleEntry {
    let mut entry = SampleEntry::hevc(hevc(), 64, 36);
    entry.format = FourCc(*format);
    if let Some(v) = entry.video.as_mut() {
        v.color = Some(ColorInfo::Nclx { primaries: 9, transfer: 18, matrix: 9, full_range: false });
        v.dolby_vision = dv;
    }
    entry
}

/// A Dolby Vision configuration of `profile` with base layer compatibility ID `id`, at level 6, so
/// a label that read the level would not show the ID.
fn dv(profile: u8, id: u8) -> Option<DolbyVisionConfig> {
    Some(DolbyVisionConfig::new(profile, 6, true, false, true, id).unwrap())
}

const FRAME: WriteSample<'static> = WriteSample { data: &[0, 0, 0, 2, 0x26, 0x01], duration: 1, composition_offset: 0, is_sync: true };

/// A two-frame 30 fps MOV of one [`hevc_entry`] track.
fn movie(format: &[u8; 4], dv: Option<DolbyVisionConfig>) -> Vec<u8> {
    let mut w = Mp4Writer::new(Cursor::new(Vec::new()), WriterOptions::new(Brand::Mov)).unwrap();
    let t = w.add_track(TrackConfig::new(hevc_entry(format, dv), 30)).unwrap();
    for _ in 0..2 {
        w.write_sample(t, FRAME).unwrap();
    }
    w.finish().unwrap().into_inner()
}

/// A fragmented MP4 whose first video track declares profile 5 and gets no frames, and whose
/// second, plain HEVC, has them all: the one FilmCraft plays.
fn fragmented_behind_an_empty_profile_5_track() -> Vec<u8> {
    let mut w = FragmentedWriter::new(Cursor::new(Vec::new()), WriterOptions::new(Brand::Mp4));
    w.add_track(TrackConfig::new(hevc_entry(b"dvh1", dv(5, 0)), 30)).unwrap();
    let played = w.add_track(TrackConfig::new(hevc_entry(b"hvc1", None), 30)).unwrap();
    for _ in 0..2 {
        w.write_sample(played, FRAME).unwrap();
    }
    w.finish().unwrap().into_inner()
}

/// A Matroska file of one 64×36 HEVC track per entry of `tracks`, each with that Dolby Vision
/// configuration as its block addition mapping; only the last gets frames (two, at 30 fps), so it
/// is the one FilmCraft plays.
fn matroska(tracks: &[Option<DolbyVisionConfig>]) -> Vec<u8> {
    let specs = tracks
        .iter()
        .map(|dv| {
            let mut spec = TrackSpec::new(TrackKind::Video, "V_MPEGH/ISO/HEVC");
            spec.codec_private = hevc().to_bytes();
            spec.video_size = Some((64, 36));
            spec.default_duration_ns = Some(FRAME_NS);
            spec.block_addition_mappings = dv.iter().map(BlockAdditionMapping::dolby_vision).collect();
            spec
        })
        .collect();
    let mut w = MkvWriter::new(Cursor::new(Vec::new()), specs, MuxOptions::default()).unwrap();
    for k in 0..2 {
        w.write_frame(tracks.len() - 1, k * FRAME_NS as i64, true, FRAME.data, None).unwrap();
    }
    w.finish().unwrap().into_inner()
}

/// 30 fps.
const FRAME_NS: u64 = 33_333_333;

/// A profile 5 movie in each container FilmCraft reads the configuration from.
fn profile_5_files() -> [(&'static str, Vec<u8>); 2] {
    [("p5.mov", movie(b"dvh1", dv(5, 0))), ("p5.mkv", matroska(&[dv(5, 0)]))]
}

fn write(dir: &Path, name: &str, bytes: &[u8]) -> String {
    let path = dir.join(name);
    std::fs::write(&path, bytes).unwrap();
    path.to_string_lossy().into_owned()
}

/// What Get Media File Properties says of the item's video.
fn properties(s: &mut Session, item: u64) -> Value {
    s.execute("file.mediaProperties", json!({"items": [item]})).unwrap()[0]["video"].clone()
}

#[test]
fn a_movie_whose_base_layer_shows_imports_and_its_information_names_the_configuration() {
    let dir = tmp_dir("dolby-vision-shown");
    let cases = [
        ("iphone.mov", movie(b"hvc1", dv(8, 4)), Some("8.4 (HLG base layer)")),
        ("dvh1.mov", movie(b"dvh1", dv(8, 4)), Some("8.4 (HLG base layer)")),
        ("plain.mov", movie(b"hvc1", None), None),
        ("fragmented.mp4", fragmented_behind_an_empty_profile_5_track(), None),
        ("iphone.mkv", matroska(&[dv(8, 4)]), Some("8.4 (HLG base layer)")),
        ("behind-an-empty-profile-5-track.mkv", matroska(&[dv(5, 0), None]), None),
    ];
    for (name, bytes, label) in cases {
        let mut s = Session::default();
        let r = s.execute("file.import", json!({"paths": [write(&dir, name, &bytes)]})).unwrap();
        assert_eq!(r["errors"], json!([]), "{name}: {r}");
        let item = r["items"][0].as_u64().unwrap_or_else(|| panic!("{name}: no item: {r}"));
        let video = properties(&mut s, item);
        assert_eq!(video["dolbyVisionLabel"].as_str(), label, "{name}");
        // The Properties dialog labels the configuration itself, in the interface language.
        let configuration = serde_json::from_value::<crate::dolby_vision::DolbyVisionSummary>(video["dolbyVision"].clone()).ok();
        assert_eq!(configuration.map(|dv| dv.label(String::from)).as_deref(), label, "{name}: {video}");
        // The Metadata panel's row takes the base layer's name from the panel's translation.
        let row = crate::panels::metadata_fields(&s.project, ItemId(item), |base| format!("<{base}>"))
            .into_iter()
            .find(|f| f.name == crate::dolby_vision::CAPTION)
            .map(|f| f.value);
        assert_eq!(row, label.map(|l| l.replacen('(', "(<", 1).replacen(')', ">)", 1)), "{name}");
    }
}

#[test]
fn profile_5_is_refused_at_import_with_its_profile_and_nothing_is_added() {
    let dir = tmp_dir("dolby-vision-refused");
    let names_the_profile = |e: &str| e.contains("Dolby Vision profile 5");
    for (name, bytes) in profile_5_files() {
        let path = write(&dir, name, &bytes);
        let mut s = Session::default();
        let before = s.project.items.len();
        // File ▸ Import reads the file in place, through the host's reader
        let e = s.execute("file.import", json!({"paths": [path]})).unwrap_err().to_string();
        assert!(e.contains(name) && names_the_profile(&e), "{e}");
        // a host without a reader (the browser) imports the bytes
        let e = crate::commands::import_bytes(&mut s, &path, bytes.into(), None).unwrap_err().to_string();
        assert!(names_the_profile(&e), "{name}: {e}");
        assert_eq!(s.project.items.len(), before, "{name}: nothing was added");
    }
}

/// A project item whose file is now profile 5 (imported before FilmCraft refused it, or the file
/// was replaced) shows the unreadable slate and says why, and background jobs don't decode it.
#[test]
fn a_project_item_of_profile_5_renders_offline_and_says_why() {
    let dir = tmp_dir("dolby-vision-item");
    let path = write(&dir, "clip.mov", &movie(b"hvc1", None));
    let mut s = Session::default();
    let item = ItemId(s.execute("file.import", json!({"paths": [path]})).unwrap()["items"][0].as_u64().unwrap());
    write(&dir, "clip.mov", &movie(b"dvh1", dv(5, 0)));
    s.media.remove(item);
    assert!(s.media.own_source(&s.project, item, &*s.services).is_none());
    assert!(s.media.source_for(&s.project, item, &*s.services).is_some(), "the slate stands in");
    let status = s.media.offline_status(item).expect("offline");
    assert_eq!(status.reason, OfflineReason::Unreadable);
    assert!(status.error.contains("Dolby Vision profile 5"), "{}", status.error);
}

/// A clip's file replaced on disk by a profile 5 movie while the project is open (Settings ▸
/// Media ▸ Automatically refresh growing files) is refused as a file opened anew is: the clip
/// says why at once and shows the unreadable slate, instead of the source of the file that was
/// there before, which no longer describes what is on disk. The clip's information describes the
/// file it refuses, not the one it replaced. A movie FilmCraft shows, written over it in turn, is
/// read again.
#[test]
fn a_watched_file_replaced_by_profile_5_is_refused_not_served_from_the_old_source() {
    let dir = tmp_dir("dolby-vision-watched");
    let path = write(&dir, "clip.mov", &movie(b"hvc1", None));
    let mut s = Session::default();
    let item = ItemId(s.execute("file.import", json!({"paths": [path]})).unwrap()["items"][0].as_u64().unwrap());
    let old = s.media.source_for(&s.project, item, &*s.services).expect("the clip's source");
    let described = properties(&mut s, item.0)["dolbyVision"].clone();
    // the first look only remembers the file
    s.execute("media.refreshChanged", json!({})).unwrap();
    // the configuration box makes the new file longer, so the look sees it changed
    write(&dir, "clip.mov", &movie(b"dvh1", dv(5, 0)));
    assert_eq!(s.execute("media.refreshChanged", json!({})).unwrap(), json!({"refreshed": []}), "not announced as refreshed");
    let status = s.media.offline_status(item).expect("refused before anything plays it");
    assert_eq!(status.reason, OfflineReason::Unreadable);
    assert!(status.error.contains("Dolby Vision profile 5"), "{}", status.error);
    let on_disk = s.execute("file.mediaPropertiesFile", json!({"path": path})).unwrap()["video"]["dolbyVision"].clone();
    assert_ne!(on_disk, described, "the replacement has another configuration");
    assert_eq!(properties(&mut s, item.0)["dolbyVision"], on_disk, "the clip describes the file it refuses, not the one it replaced");
    let identity = s.project.item(item).and_then(|i| i.as_media()).and_then(|m| m.identity);
    assert_eq!(identity, crate::relink::identity_of(&*s.services, &path).ok(), "relinking compares with the file it refuses");
    let now = s.media.source_for(&s.project, item, &*s.services).expect("the slate stands in");
    assert!(!std::sync::Arc::ptr_eq(&old, &now), "the monitors don't play the old file's source");
    assert!(s.media.own_source(&s.project, item, &*s.services).is_none(), "nor do background jobs");
    write(&dir, "clip.mov", &movie(b"hvc1", None));
    assert_eq!(s.execute("media.refreshChanged", json!({})).unwrap(), json!({"refreshed": [item.0]}));
    assert!(s.media.offline_status(item).is_none(), "{:?}", s.media.offline_status(item));
}

/// Opening a file to use it refuses one FilmCraft can't show; opening it to look at it does not:
/// Get Media File Properties for ▸ File…, the Media Browser and `filmcraft-cli probe` still read
/// the file and say what it is.
#[test]
fn refused_files_are_still_described_by_file_properties_and_probe() {
    let dir = tmp_dir("dolby-vision-described");
    for (name, bytes) in profile_5_files() {
        let path = write(&dir, name, &bytes);
        let mut s = Session::default();
        let r = s.execute("file.mediaPropertiesFile", json!({"path": path})).unwrap();
        assert!(r["video"]["dolbyVisionLabel"].as_str().is_some_and(|label| label.starts_with("5.")), "{name}: {r}");
        assert_eq!(r["video"]["dolbyVision"]["profile"], 5, "{name}: {r}");
        let browsed = crate::media_browser::probe(&mut s, &path).and_then(|info| info.video).and_then(|video| video.dolby_vision);
        assert_eq!(browsed.map(|dv| dv.profile), Some(5), "{name}: the Media Browser");
        // `filmcraft-cli probe` opens the bytes this way and prints the info as it is
        let probed = serde_json::to_value(filmcraft_codecs::open_bytes(name, bytes.into()).unwrap().info()).unwrap();
        assert_eq!(probed["video"]["dolby_vision"]["profile"], 5, "{name}: {probed}");
    }
}
