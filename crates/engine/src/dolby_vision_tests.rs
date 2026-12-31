//! A movie's Dolby Vision configuration: one whose base layer shows on its own imports and is named
//! in the clip's information. Profile 5 is refused where a media file is taken into use; a
//! timeline document keeps it linked and names the file among the import's offline files. A clip
//! that already has one shows the unreadable slate with its sound, and the configuration is still
//! described where the movie is only looked at. The movies are made here with craft-media's writers; nothing decodes their
//! frames, so the samples are not real HEVC.

use std::io::Cursor;
use std::ops::Range;
use std::path::Path;

use filmcraft_isobmff::boxes::BoxIter;
use filmcraft_isobmff::{
    Brand, ColorInfo, DolbyVisionConfig, FourCc, FragmentedWriter, HevcConfig, Mp4Writer, PcmConfig, SampleEntry, TrackConfig, WriteSample, WriterOptions,
};
use filmcraft_matroska::{BlockAdditionMapping, MkvWriter, MuxOptions, TrackKind, TrackSpec};
use filmcraft_media::{FrameRequest, MediaSource};
use filmcraft_project::{ItemId, MediaRef};
use filmcraft_render::SourceProvider;
use filmcraft_render::offline::OfflineReason;
use serde_json::{Value, json};

use crate::Session;
use crate::media_pool::PoolProvider;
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

/// The sample rate of the movies' sound, and of what the tests hear of it.
const RATE: u32 = 48_000;

/// A two-frame 30 fps MOV of one [`hevc_entry`] track, with as long a track of mono PCM sound at a
/// steady level.
fn movie(format: &[u8; 4], dv: Option<DolbyVisionConfig>) -> Vec<u8> {
    let mut w = Mp4Writer::new(Cursor::new(Vec::new()), WriterOptions::new(Brand::Mov)).unwrap();
    let t = w.add_track(TrackConfig::new(hevc_entry(format, dv), 30)).unwrap();
    let pcm = PcmConfig { bits: 16, float: false, big_endian: false, signed: true, channels: 1, sample_rate: f64::from(RATE) };
    let sound = w.add_track(TrackConfig::new(SampleEntry::pcm(pcm), RATE)).unwrap();
    for _ in 0..2 {
        w.write_sample(t, FRAME).unwrap();
    }
    let samples = RATE * 2 / 30;
    let data: Vec<u8> = (0..samples).flat_map(|_| 8192i16.to_le_bytes()).collect();
    w.write_sample(sound, WriteSample { data: &data, duration: samples, composition_offset: 0, is_sync: true }).unwrap();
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

fn import(s: &mut Session, path: &str) -> ItemId {
    ItemId(s.execute("file.import", json!({"paths": [path]})).unwrap()["items"][0].as_u64().unwrap())
}

/// The loudest sample of `src`'s sound over its whole length: 0 for silence.
fn loudest(src: &dyn MediaSource) -> f32 {
    let frames = (src.info().duration.seconds() * f64::from(RATE)) as usize;
    src.audio(0, frames, RATE).unwrap().channels.iter().flatten().fold(0.0, |loudest, sample| loudest.max(sample.abs()))
}

/// Whether `src`'s first frame is the unreadable slate of the file `name`, as the monitors ask for
/// it and as the renderer does (unturned).
fn shows_the_unreadable_slate(src: &dyn MediaSource, name: &str) -> bool {
    let v = src.info().video.as_ref().unwrap();
    let slate = filmcraft_render::offline::slate_rgba8(v.width as usize, v.height as usize, name, OfflineReason::Unreadable);
    let req = FrameRequest { time: filmcraft_time::Tick::ZERO, scale: 1.0 };
    src.video_frame(req).is_ok_and(|f| f.to_rgba8() == slate) && src.video_frame_unturned(req).is_ok_and(|(f, _)| f.to_rgba8() == slate)
}

/// The items a job reports having drawn the slate for, each with its file and the word for why.
fn drawn_as_slates(job: &PoolProvider) -> Vec<(u64, String, &'static str)> {
    job.offline_used().into_iter().map(|m| (m.item, m.path, m.status)).collect()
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

/// A session with the clip `name`, imported from a plain HEVC movie and edited into a sequence of
/// its own, whose file now has the configuration `dv`, as a project opened again finds it.
fn reopened(dir: &Path, name: &str, dv: Option<DolbyVisionConfig>) -> (Session, ItemId) {
    let path = write(dir, name, &movie(b"hvc1", None));
    let mut s = Session::default();
    let item = import(&mut s, &path);
    s.execute("file.newSequenceFromClip", json!({"items": [item.0]})).unwrap();
    write(dir, name, &movie(b"dvh1", dv));
    s.media.remove(item);
    (s, item)
}

/// A project item whose file is now profile 5 (imported before FilmCraft refused it, or the file
/// was replaced) shows the unreadable slate instead of its picture, in the monitors and in
/// background jobs, and says why as soon as it is opened, as a picture FilmCraft can't decode does.
/// Its sound still plays and exports as the same clip's does from a profile 8.1 file.
#[test]
fn a_project_item_of_profile_5_renders_offline_and_says_why() {
    let dir = tmp_dir("dolby-vision-item");
    // What the export and then the monitors hear of the clip, with its file in each configuration.
    let heard = [("8.1.mov", dv(8, 1)), ("5.mov", dv(5, 0))].map(|(name, dv)| {
        let (mut s, item) = reopened(&dir, name, dv);
        let wav = dir.join(name).with_extension("wav");
        s.execute("file.exportMedia", json!({"path": wav.to_string_lossy(), "format": "wav", "wait": true})).unwrap();
        let exported = filmcraft_media::wav::WavSource::parse("export.wav", std::fs::read(&wav).unwrap().into()).unwrap();
        let played = s.media.source_for(&s.project, item, &*s.services).expect("the clip's source");
        let heard = (loudest(&exported), loudest(&*played));
        if name == "5.mov" {
            let status = s.media.offline_status(item).expect("said before a frame is shown");
            assert_eq!(status.reason, OfflineReason::Unreadable);
            assert!(status.error.contains("Dolby Vision profile 5"), "{}", status.error);
            assert!(shows_the_unreadable_slate(&*played, name), "the monitors");
            let job = s.media.full_res_provider(s.project.clone(), s.services.clone()).own_sources().source(item).expect("a job's source");
            assert!(shows_the_unreadable_slate(&*job, name), "a background job");
        } else {
            assert_eq!(s.media.offline_status(item), None);
        }
        heard
    });
    let [(exported, played), refused] = heard;
    assert!(exported > 0.0 && played > 0.0, "the profile 8.1 clip is heard: {heard:?}");
    assert_eq!(refused, (exported, played), "the profile 5 clip sounds the same");
}

/// A clip's file replaced on disk by a profile 5 movie while the project is open (Settings ▸
/// Media ▸ Automatically refresh growing files) is read again as any replaced file is, and its
/// picture is refused as a file opened anew is: the clip says why at once and shows the unreadable
/// slate, in the monitors and in background jobs, instead of the source of the file that was there
/// before, which no longer describes what is on disk. Its sound plays, and its information
/// describes the new file. A movie FilmCraft shows, written over it in turn, is read again.
#[test]
fn a_watched_file_replaced_by_profile_5_is_refused_not_served_from_the_old_source() {
    let dir = tmp_dir("dolby-vision-watched");
    let path = write(&dir, "clip.mov", &movie(b"hvc1", None));
    let mut s = Session::default();
    let item = import(&mut s, &path);
    let old = s.media.source_for(&s.project, item, &*s.services).expect("the clip's source");
    let described = properties(&mut s, item.0)["dolbyVision"].clone();
    // an export that opened the file before it was replaced
    let export = s.media.full_res_provider(s.project.clone(), s.services.clone()).own_sources().recording();
    export.source(item).expect("the export's source");
    // the first look only remembers the file
    s.execute("media.refreshChanged", json!({})).unwrap();
    // the configuration box makes the new file longer, so the look sees it changed
    write(&dir, "clip.mov", &movie(b"dvh1", dv(5, 0)));
    assert_eq!(s.execute("media.refreshChanged", json!({})).unwrap(), json!({"refreshed": [item.0]}), "read again as any replaced file is");
    let status = s.media.offline_status(item).expect("refused before anything plays it");
    assert_eq!(status.reason, OfflineReason::Unreadable);
    assert!(status.error.contains("Dolby Vision profile 5"), "{}", status.error);
    let on_disk = s.execute("file.mediaPropertiesFile", json!({"path": path})).unwrap()["video"]["dolbyVision"].clone();
    assert_ne!(on_disk, described, "the replacement has another configuration");
    assert_eq!(properties(&mut s, item.0)["dolbyVision"], on_disk, "the clip describes the file it refuses, not the one it replaced");
    let identity = s.project.item(item).and_then(|i| i.as_media()).and_then(|m| m.identity);
    assert_eq!(identity, crate::relink::identity_of(&*s.services, &path).ok(), "relinking compares with the file it refuses");
    let now = s.media.source_for(&s.project, item, &*s.services).expect("the clip's source");
    assert!(!std::sync::Arc::ptr_eq(&old, &now), "the monitors don't play the old file's source");
    assert!(shows_the_unreadable_slate(&*now, "clip.mov"), "the monitors show the slate");
    assert!(loudest(&*now) > 0.0, "and play the sound");
    let job = s.media.full_res_provider(s.project.clone(), s.services.clone()).own_sources().source(item).expect("a job's source");
    assert!(shows_the_unreadable_slate(&*job, "clip.mov"), "background jobs show the slate too");
    assert_eq!(export.offline_used(), [], "the export reads the file it opened, which shows");
    write(&dir, "clip.mov", &movie(b"hvc1", None));
    assert_eq!(s.execute("media.refreshChanged", json!({})).unwrap(), json!({"refreshed": [item.0]}));
    assert!(s.media.offline_status(item).is_none(), "{:?}", s.media.offline_status(item));
}

/// A source kept open across the file it reads being replaced — the copy a background job holds, an
/// export started before the replacement — keeps showing what its own bytes are: a kept source of
/// the refused file still answers a frame with the slate. What it doesn't keep is the item: its
/// frame must not write the old refusal back as the clip's record, or the playable replacement
/// reads as unreadable and Create Proxies refuses it. The job still says which clip it drew the
/// slate for.
#[test]
fn a_kept_source_does_not_make_the_replaced_clip_unreadable_again() {
    let dir = tmp_dir("dolby-vision-kept");
    let path = write(&dir, "clip.mov", &movie(b"hvc1", None));
    let mut s = Session::default();
    let item = import(&mut s, &path);
    // the first look only remembers the file; the next reads it again as profile 5
    s.execute("media.refreshChanged", json!({})).unwrap();
    write(&dir, "clip.mov", &movie(b"dvh1", dv(5, 0)));
    assert_eq!(s.execute("media.refreshChanged", json!({})).unwrap(), json!({"refreshed": [item.0]}));
    assert!(s.media.offline_status(item).is_some(), "the clip refuses the file it now has");
    // a job takes its source of the refused file, and keeps it across the replacement
    let job = s.media.full_res_provider(s.project.clone(), s.services.clone()).own_sources().recording();
    let kept = job.source(item).expect("a job's source");
    write(&dir, "clip.mov", &movie(b"hvc1", None));
    assert_eq!(s.execute("media.refreshChanged", json!({})).unwrap(), json!({"refreshed": [item.0]}));
    assert!(s.media.offline_status(item).is_none(), "the playable replacement cleared the record");
    // the kept source still shows its own picture: the slate the refused file gives
    assert!(shows_the_unreadable_slate(&*kept, "clip.mov"), "the kept source keeps its slate");
    // and that slate stays the kept source's own: the clip is none the worse for it
    assert!(s.media.offline_status(item).is_none(), "the clip stays readable, so media.createProxies takes it: {:?}", s.media.offline_status(item));
    assert_eq!(drawn_as_slates(&job), [(item.0, path, "unreadable")]);
}

/// A background job reads the files its own copy of the project names, and can open one only once
/// its clip was linked to another file: a proxy job waits for the ones before it. If the old file
/// is one FilmCraft can't show by then, the job shows the slate and says so, and the clip, which no
/// longer reads that file, stays readable.
#[test]
fn a_job_opening_the_file_a_clip_was_linked_away_from_does_not_make_the_clip_unreadable() {
    let dir = tmp_dir("dolby-vision-linked-away");
    let old = write(&dir, "old.mov", &movie(b"hvc1", None));
    let new = write(&dir, "new.mov", &movie(b"hvc1", None));
    let mut s = Session::default();
    let item = import(&mut s, &old);
    let (project, as_of) = (s.project.clone(), s.media.last_change());
    let render = s.media.full_res_provider(project.clone(), s.services.clone()).own_sources().recording();
    s.execute("media.relink", json!({"item": item.0, "path": new, "force": true})).unwrap();
    write(&dir, "old.mov", &movie(b"dvh1", dv(5, 0)));
    let rendered = render.source(item).expect("a render's source");
    let (copied, _) = s.media.open_copy(&project, item, &*s.services, as_of).expect("a proxy job's copy");
    for (job, src) in [("a render", rendered), ("a proxy job", copied)] {
        assert!(shows_the_unreadable_slate(&*src, "old.mov"), "{job} reads the old file");
        assert_eq!(s.media.offline_status(item), None, "{job} says nothing of the file the clip has now");
    }
    assert_eq!(drawn_as_slates(&render), [(item.0, old, "unreadable")]);
}

/// Opening a project installs a new media pool and lets the old one go, so the handle a cached
/// source's wrapper holds back to the pool's cache must be weak: if it were strong, the cache
/// would own the wrapper and the wrapper would own the cache, and every project open since would
/// keep the old pool's cached file sources and their decoders alive.
#[test]
fn a_replaced_pool_frees_the_sources_it_cached() {
    let dir = tmp_dir("dolby-vision-pool-freed");
    let (s, item) = reopened(&dir, "p5.mov", dv(5, 0));
    let pool = s.media.clone();
    let cached = pool.source_for(&s.project, item, &*s.services).expect("the clip's source");
    let freed = std::sync::Arc::downgrade(&cached);
    drop(cached);
    drop(pool);
    drop(s);
    assert!(freed.upgrade().is_none(), "the replaced pool kept its cached source alive");
}

/// A clip isn't linked to a file FilmCraft can't show, by a checked relink or a forced one, and the
/// error says why. Nor does such a file stand in for the clip as its proxy: attaching one is
/// refused, and one attached past the check is passed over for the clip's own file.
#[test]
fn profile_5_is_refused_as_a_clip_s_new_file_and_as_its_proxy() {
    let dir = tmp_dir("dolby-vision-linked");
    let names_the_profile = |e: &str| e.contains("Dolby Vision profile 5");
    // every check that would fail first is off, so only what the file is can refuse it
    let unchecked = json!({"fileName": false, "extension": false, "clipId": false, "duration": false, "metadata": false});
    let plain = write(&dir, "plain.mov", &movie(b"hvc1", None));
    for (name, bytes) in profile_5_files() {
        let refused = write(&dir, name, &bytes);
        let mut s = Session::default();
        let item = import(&mut s, &plain);
        for force in [false, true] {
            let e = s.execute("media.relink", json!({"item": item.0, "path": refused, "match": unchecked, "force": force})).unwrap_err().to_string();
            assert!(names_the_profile(&e), "{name}, forced: {force}: {e}");
        }
        let file = s.project.item(item).and_then(|i| i.as_media()).map(|m| m.media.clone());
        assert_eq!(file, Some(MediaRef::File { path: plain.clone() }), "{name}: the clip keeps its file");
        let e = s.execute("media.attachProxies", json!({"item": item.0, "path": refused})).unwrap_err().to_string();
        assert!(names_the_profile(&e), "{name}: {e}");
    }
    // A MOV with sound: a proxy that stood in would give the clip its sound as well.
    let refused = write(&dir, "proxy.mov", &movie(b"dvh1", dv(5, 0)));
    let mut s = Session::default();
    let item = import(&mut s, &plain);
    s.execute("media.attachProxies", json!({"item": item.0, "path": refused, "force": true})).unwrap();
    s.media.set_use_proxies(true);
    assert_eq!(s.media.audio_source_path(&s.project, item, &*s.services), Some(plain), "the clip's own file plays");
}

/// A timeline document whose media FilmCraft can't show keeps the clip linked, as a project opened
/// again does, so its sound plays and the clip says why its picture doesn't. The import reports the
/// file with the ones that are offline, not among those it linked.
#[test]
fn a_timeline_import_reports_media_it_can_t_show_as_offline() {
    let dir = tmp_dir("dolby-vision-timeline");
    for (name, dv, linked) in [("8.4.mov", dv(8, 4), 1), ("5.mov", dv(5, 0), 0)] {
        let (mut s, _) = reopened(&dir, name, dv);
        let timeline = dir.join(name).with_extension("xml").to_string_lossy().into_owned();
        s.execute("file.exportInterchange", json!({"format": "xml", "path": timeline})).unwrap();
        let mut s = Session::default();
        let r = s.execute("file.import", json!({"paths": [timeline]})).unwrap()["documents"][0].clone();
        let offline: Vec<_> = r["offlineMedia"].as_array().unwrap().iter().filter_map(Value::as_str).filter(|p| p.ends_with(name)).collect();
        assert_eq!((&r["linkedMedia"], offline.len()), (&json!(linked), 1 - linked), "{name}: {r}");
        let (item, _) = s.project.items.iter().find(|(_, i)| i.as_media().is_some()).expect("the clip");
        let played = s.media.source_for(&s.project, *item, &*s.services).expect("the clip's source");
        assert!(loudest(&*played) > 0.0, "{name}: the sound plays");
    }
}

/// Taking a file into use refuses one FilmCraft can't show; looking at it does not: Get Media File
/// Properties for ▸ File…, the Media Browser and `filmcraft-cli probe` still read the file and say
/// what it is.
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

// --- movies whose video track names more than one sample description ---
//
// A track's samples each name one of its sample descriptions, through the `stsc` row of their
// chunk; what a decoder is made from, and what describes the picture, is that named entry — the
// first entry can belong to samples that are never decoded. The craft-media writer gives a track
// one description, so these helpers write an ordinary movie and splice a second description into
// its video track's `stsd`, re-pointing the `stsc` rows. The writer puts `moov` after `mdat`, so
// a splice only has to grow the `stsd` and the boxes that hold it: the sample offsets keep
// pointing where they were.

/// Which sample descriptions a spliced track's samples name: all of them the second one (`All`),
/// or one sample per description, first sample first (`Both`: the size of the first sample,
/// where the single chunk splits), or that split with the first sample naming no description at
/// all (`UnnamedFirst`): indices are 1-based, so a writer never names 0 — a damaged file can.
enum Named {
    All,
    Both(usize),
    UnnamedFirst(usize),
}

/// The boxes of `kind` among those in `bytes[within]`, each as the start of its header, of its
/// payload, and its end: file offsets, which stay usable while the bytes are edited.
fn find_boxes(bytes: &[u8], within: Range<usize>, kind: &[u8; 4]) -> Vec<(usize, usize, usize)> {
    BoxIter::within(bytes, within)
        .map(|b| b.expect("the boxes of a written movie are well-formed"))
        .filter(|b| b.kind.0 == *kind)
        .map(|b| (b.offset, b.payload_range().start, b.end()))
        .collect()
}

/// The first box of `kind` in `bytes[within]`.
fn find_box(bytes: &[u8], within: Range<usize>, kind: &[u8; 4]) -> (usize, usize, usize) {
    let found = find_boxes(bytes, within, kind).first().copied();
    found.unwrap_or_else(|| panic!("a written movie has its '{}' box", String::from_utf8_lossy(kind)))
}

/// Where the movie's video track keeps its sample tables: the headers of every box a splice in
/// the `stbl` grows, and the `stsd`, `stsc` and `stco` boxes (header, payload start, end).
struct Stbl {
    grow: Vec<usize>,
    stsd: (usize, usize, usize),
    stsc: (usize, usize, usize),
    stco: (usize, usize, usize),
}

fn video_stbl(bytes: &[u8]) -> Stbl {
    let moov = find_box(bytes, 0..bytes.len(), b"moov");
    for trak in find_boxes(bytes, moov.1..moov.2, b"trak") {
        let mdia = find_box(bytes, trak.1..trak.2, b"mdia");
        // `hdlr`: version and flags, the predefined word, then the handler's type.
        let hdlr = find_box(bytes, mdia.1..mdia.2, b"hdlr");
        if &bytes[hdlr.1 + 8..hdlr.1 + 12] != b"vide" {
            continue;
        }
        let minf = find_box(bytes, mdia.1..mdia.2, b"minf");
        let stbl = find_box(bytes, minf.1..minf.2, b"stbl");
        return Stbl {
            grow: [moov.0, trak.0, mdia.0, minf.0, stbl.0].to_vec(),
            stsd: find_box(bytes, stbl.1..stbl.2, b"stsd"),
            stsc: find_box(bytes, stbl.1..stbl.2, b"stsc"),
            stco: find_box(bytes, stbl.1..stbl.2, b"stco"),
        };
    }
    panic!("the movie has no video track")
}

/// The sample-entry box `entry` writes: what a one-entry movie of it holds in its `stsd`, lifted
/// whole (the writer gives a track the entry it is configured with; this is how to get a second
/// description's bytes from the same types).
fn entry_bytes(entry: SampleEntry) -> Vec<u8> {
    let mut w = Mp4Writer::new(Cursor::new(Vec::new()), WriterOptions::new(Brand::Mov)).unwrap();
    w.add_track(TrackConfig::new(entry, 30)).unwrap();
    let file = w.finish().unwrap().into_inner();
    let stbl = video_stbl(&file);
    file[stbl.stsd.1 + 8..stbl.stsd.2].to_vec()
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap())
}

fn put_u32(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_be_bytes());
}

/// Add `by` to the size word of every box whose header starts at a position of `boxes`.
fn grow(bytes: &mut [u8], boxes: impl IntoIterator<Item = usize>, by: usize) {
    for at in boxes {
        let size = u32_at(bytes, at) + u32::try_from(by).unwrap();
        put_u32(bytes, at, size);
    }
}

/// Splice `description` into the movie's video track as its second sample description, and point
/// the samples at what `named` names. Fields in place first, then the size words, then the
/// insertions from the highest offset down, so each earlier position still counts what it did.
fn add_description(movie: &[u8], description: &[u8], named: Named) -> Vec<u8> {
    let mut bytes = movie.to_vec();
    let stbl = video_stbl(&bytes);
    // In the `stsd` payload, version and flags then the count: the first entry box follows.
    let first_entry = stbl.stsd.1 + 8;
    let first_end = first_entry + u32_at(&bytes, first_entry) as usize;
    // An `stsc` row is (first chunk, samples per chunk, sample description), and the `stco`
    // holds the chunk offsets, both under their counts.
    let rows = u32_at(&bytes, stbl.stsc.1 + 4) as usize;
    // the description count grows with the entry
    let count = u32_at(&bytes, stbl.stsd.1 + 4) + 1;
    put_u32(&mut bytes, stbl.stsd.1 + 4, count);
    let mut splices: Vec<(usize, Vec<u8>)> = Vec::new();
    match &named {
        Named::All => {
            for r in 0..rows {
                put_u32(&mut bytes, stbl.stsc.1 + 8 + 12 * r + 8, 2);
            }
        }
        Named::Both(first_sample) | Named::UnnamedFirst(first_sample) => {
            assert_eq!(rows, 1, "the movie's video is one chunk of its two samples");
            assert_eq!(u32_at(&bytes, stbl.stsc.1 + 12), 2);
            put_u32(&mut bytes, stbl.stsc.1 + 12, 1);
            if matches!(named, Named::UnnamedFirst(_)) {
                // the first sample's row names no description: 0, below the first index of 1
                put_u32(&mut bytes, stbl.stsc.1 + 16, 0);
            }
            // the second chunk: one sample, naming the second description, starting where the
            // first sample ends
            put_u32(&mut bytes, stbl.stsc.1 + 4, 2);
            splices.push((stbl.stsc.2, [2u32.to_be_bytes(), 1u32.to_be_bytes(), 2u32.to_be_bytes()].concat()));
            let second_chunk = u32_at(&bytes, stbl.stco.1 + 8) as usize + first_sample;
            put_u32(&mut bytes, stbl.stco.1 + 4, 2);
            splices.push((stbl.stco.2, (second_chunk as u32).to_be_bytes().to_vec()));
        }
    }
    let split = matches!(named, Named::Both(_) | Named::UnnamedFirst(_));
    grow(&mut bytes, stbl.grow.iter().copied(), description.len() + usize::from(split) * 16);
    grow(&mut bytes, [stbl.stsd.0], description.len());
    if split {
        grow(&mut bytes, [stbl.stsc.0], 12);
        grow(&mut bytes, [stbl.stco.0], 4);
    }
    splices.push((first_end, description.to_vec()));
    splices.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
    for (at, insert) in splices {
        bytes.splice(at..at, insert);
    }
    bytes
}

#[test]
fn a_profile_5_description_no_sample_names_does_not_refuse_a_movie_that_shows() {
    let dir = tmp_dir("dolby-vision-unused-description");
    // slot 1 declares profile 5 and plays no part: the movie is the 8.4 its samples name.
    let bytes = add_description(&movie(b"dvh1", dv(5, 0)), &entry_bytes(hevc_entry(b"hvc1", dv(8, 4))), Named::All);
    let mut s = Session::default();
    let item = import(&mut s, &write(&dir, "plays-8-4.mov", &bytes)).0;
    let video = properties(&mut s, item);
    assert_eq!(video["dolbyVisionLabel"].as_str(), Some("8.4 (HLG base layer)"), "{video}");
    // The view a browser's decoder is configured from names the same description: the second one.
    let src = filmcraft_codecs::Mp4Source::open("plays-8-4.mov", bytes.clone().into()).expect("open");
    assert_eq!(
        src.played_video().expect("a video track to play").description().map(|e| e.format.to_string()).as_deref(),
        Some("hvc1"),
        "the samples name the second description"
    );
    // The source reports the description the samples name, and no switch between descriptions.
    let probed = serde_json::to_value(filmcraft_codecs::open_bytes("plays-8-4.mov", bytes.into()).unwrap().info()).unwrap();
    assert_eq!(probed["video"]["dolby_vision"]["profile"], 8, "{probed}");
    assert!(probed["video"].get("dolby_vision_switches").is_none(), "{probed}: all samples name one description");
}

#[test]
fn a_movie_whose_samples_all_name_a_profile_5_description_is_refused_although_an_earlier_one_shows() {
    let dir = tmp_dir("dolby-vision-named-profile-5");
    // slot 1 is a showable 8.4 no sample plays; every sample names slot 2's profile 5.
    let bytes = add_description(&movie(b"hvc1", dv(8, 4)), &entry_bytes(hevc_entry(b"dvh1", dv(5, 0))), Named::All);
    let mut s = Session::default();
    let before = s.project.items.len();
    let e = s.execute("file.import", json!({"paths": [write(&dir, "plays-5.mov", &bytes)]})).unwrap_err().to_string();
    assert!(e.contains("Dolby Vision profile 5"), "{e}");
    assert_eq!(s.project.items.len(), before, "nothing was added");
}

#[test]
fn a_movie_whose_samples_switch_dolby_vision_configuration_is_refused_as_unsupported() {
    let dir = tmp_dir("dolby-vision-switching");
    // The samples split over an 8.4 description and one that can't show: profile 5, or a profile
    // 8 whose base layer is none, or the first sample names no description — read as the decoder
    // reads it, that sample is the first description's 8.4 — while the second names profile 5.
    // One configuration cannot speak for both, and one decoder is made for the track, so the
    // combination is unsupported.
    for (name, format, other, named) in [
        ("profile-5", b"dvh1", dv(5, 0), Named::Both(FRAME.data.len())),
        ("8-0", b"hvc1", dv(8, 0), Named::Both(FRAME.data.len())),
        ("unnamed-first-sample", b"dvh1", dv(5, 0), Named::UnnamedFirst(FRAME.data.len())),
    ] {
        let bytes = add_description(&movie(b"hvc1", dv(8, 4)), &entry_bytes(hevc_entry(format, other)), named);
        let mut s = Session::default();
        let before = s.project.items.len();
        let e = s.execute("file.import", json!({"paths": [write(&dir, &format!("{name}.mov"), &bytes)]})).unwrap_err().to_string();
        assert!(e.contains("Dolby Vision") && e.contains("changes between samples"), "{name}: {e}");
        assert_eq!(s.project.items.len(), before, "{name}: nothing was added");
        // Looking at the file still says what it is: the configuration of the description the
        // decoder is made from, and that the samples switch between descriptions.
        let probed = serde_json::to_value(filmcraft_codecs::open_bytes("switches.mov", bytes.into()).unwrap().info()).unwrap();
        assert_eq!(probed["video"]["dolby_vision"]["profile"], 8, "{name}: {probed}");
        assert_eq!(probed["video"]["dolby_vision_switches"], true, "{name}: {probed}");
    }
}

/// A file cut short still lists the frames it lost. A configuration that only those frames name
/// refuses nothing: the clip ends before it.
#[test]
fn a_movie_cut_short_before_its_configuration_changes_imports_with_the_frames_it_holds() {
    let dir = tmp_dir("dolby-vision-cut-before-the-switch");
    let mut bytes = add_description(&movie(b"hvc1", dv(8, 4)), &entry_bytes(hevc_entry(b"dvh1", dv(5, 0))), Named::Both(FRAME.data.len()));
    // the second chunk, the one frame of profile 5, starts where the file ends
    let (second_chunk, end) = (video_stbl(&bytes).stco.1 + 12, bytes.len() as u32);
    put_u32(&mut bytes, second_chunk, end);
    let mut s = Session::default();
    let item = import(&mut s, &write(&dir, "cut.mov", &bytes)).0;
    let video = properties(&mut s, item);
    assert_eq!(video["dolbyVisionLabel"].as_str(), Some("8.4 (HLG base layer)"), "{video}");
}

#[test]
fn a_movie_whose_descriptions_agree_on_dolby_vision_imports_although_its_samples_switch_between_them() {
    let dir = tmp_dir("dolby-vision-agreeing-descriptions");
    // Samples switch descriptions, but both describe the same configuration: it still says what
    // every frame is, so the movie plays as it always did.
    let bytes = add_description(&movie(b"hvc1", dv(8, 4)), &entry_bytes(hevc_entry(b"dvh1", dv(8, 4))), Named::Both(FRAME.data.len()));
    let mut s = Session::default();
    let item = import(&mut s, &write(&dir, "same-profile.mov", &bytes)).0;
    let video = properties(&mut s, item);
    assert_eq!(video["dolbyVisionLabel"].as_str(), Some("8.4 (HLG base layer)"), "{video}");
}
