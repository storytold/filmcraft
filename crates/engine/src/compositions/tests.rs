use super::*;
use crate::media_test_util::tmp_dir;
use filmcraft_geom::Vec2;
use filmcraft_media::{Generator, generators::GeneratorSource};
use filmcraft_project::{ItemId, ParamValue, SequenceSettings, TrackKind};
use filmcraft_time::TimeRange;
use std::sync::Arc;

// Synthetic saved revisions. Both compositions intentionally share a display
// name. A save deletes the first and changes the second without changing its ID.
fn entries(path: &Path) -> Result<Vec<Entry>, String> {
    let saved = std::fs::read(path).map_err(|e| e.to_string())? == b"saved";
    let entry = |id, width| Entry {
        id,
        name: "Lower third".into(),
        folder: format!("Group {id}"),
        width,
        height: 90,
        duration: Tick::from_seconds_f64(3.0),
        frame_rate: FrameRate::FPS_24,
        par: (1, 1),
        has_audio: id == 44,
        root: id == 41,
    };
    Ok(if saved { vec![entry(42, 480)] } else { vec![entry(41, 160), entry(42, 320), entry(43, 320), entry(44, 160)] })
}

fn source(path: &Path, id: u64) -> Result<SharedSource, String> {
    let e = entries(path)?.into_iter().find(|e| e.id == id).ok_or("missing composition")?;
    Ok(Arc::new(GeneratorSource::new(Generator::TransparentVideo, e.width, e.height, e.frame_rate, e.duration)))
}

fn width(s: &Session, item: ItemId) -> u32 {
    let src = s.media.full_res_source(&s.project, item, &*s.services).unwrap();
    src.info().video.as_ref().unwrap().width
}

struct BrokenMix(MediaInfo, RenderIssues);
impl filmcraft_media::MediaSource for BrokenMix {
    fn info(&self) -> &MediaInfo {
        &self.0
    }
    fn video_frame(&self, _: filmcraft_media::FrameRequest) -> filmcraft_media::Result<Arc<filmcraft_frame::VideoFrame>> {
        self.1.report("failed to render the selected composition");
        Err(MediaError::Decode("failed picture".into()))
    }
    fn audio(&self, _: i64, _: usize, _: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
        self.1.report("failed to mix the selected composition");
        Err(MediaError::Decode("failed mix".into()))
    }
}

fn install() {
    static INSTALL: std::sync::Once = std::sync::Once::new();
    INSTALL.call_once(|| {
        register(
            |path| Ok(Selection { entries: entries(path)?, confirm: Some(Box::new(|| panic!("commands cannot grant project trust"))) }),
            |path, id, issues| {
                if id == 44 {
                    let e = entries(path)?.into_iter().find(|e| e.id == id).ok_or("missing composition")?;
                    return Ok(Arc::new(BrokenMix(media_info(&e), issues)));
                }
                source(path, id)
            },
            |_, ids| if ids.contains(&43) { Err("cannot render a template".into()) } else { Ok(()) },
        )
        .unwrap();
    });
}

#[test]
fn composition_failure_cannot_publish_silence_or_a_missing_picture() {
    install();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mix.ecproj");
    std::fs::write(&path, b"first").unwrap();
    let mut s = Session::default();
    let result = s.execute(IMPORT, json!({"path":path,"compositions":[44]})).unwrap();
    let item = ItemId(result["items"][0].as_u64().unwrap());
    let p = Arc::make_mut(&mut s.project);
    let rate = FrameRate::FPS_24;
    let seq = p.new_sequence("Test", SequenceSettings { width: 160, height: 90, frame_rate: rate, ..Default::default() }, 1, 1, None);
    let clip = p.make_track_item(item, TrackKind::Audio, Tick::ZERO, TimeRange::new(Tick::ZERO, rate.tick_of(2)), rate).unwrap();
    p.sequence_mut(seq).unwrap().audio_tracks[0].items.push(clip);
    let picture = p.make_track_item(item, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, rate.tick_of(2)), rate).unwrap();
    p.sequence_mut(seq).unwrap().video_tracks[0].items.push(picture);
    s.state.active_sequence = Some(seq);
    s.state.open_sequences = vec![seq];
    s.execute("captions.add", json!({"seconds": 0, "durationSeconds": 0.04, "text": "New captions"})).unwrap();
    let captions = dir.path().join("mix.srt");
    for (format, failure) in [("wav", "failed to mix"), ("gif", "failed to render")] {
        let output = dir.path().join(format!("mix.{format}"));
        std::fs::write(&output, b"previous").unwrap();
        std::fs::write(&captions, b"previous captions").unwrap();
        let result = s.execute("file.exportMedia", json!({"path":output,"format":format,"captionSidecar":"srt","wait":true}));
        let reason = match result {
            Err(e) => e.to_string(),
            Ok(_) => s.jobs.last().unwrap().progress.error.lock().unwrap().clone().unwrap_or_default(),
        };
        assert!(reason.contains(failure), "{format}: {reason}");
        assert_eq!(std::fs::read(&output).unwrap(), b"previous");
        assert_eq!(std::fs::read(&captions).unwrap(), b"previous captions", "{format}: captions wait for the movie");
        assert!(s.media.composition_issues.take().is_none(), "export failures cannot leak into the monitor");
    }
}

#[test]
fn composition_export_replaces_captions_after_the_movie() {
    install();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mix.ecproj");
    std::fs::write(&path, b"first").unwrap();
    let mut s = Session::default();
    let result = s.execute(IMPORT, json!({"path":path,"compositions":[42]})).unwrap();
    let item = ItemId(result["items"][0].as_u64().unwrap());
    let p = Arc::make_mut(&mut s.project);
    let rate = FrameRate::FPS_24;
    let seq = p.new_sequence("Test", SequenceSettings { width: 160, height: 90, frame_rate: rate, ..Default::default() }, 1, 0, None);
    let picture = p.make_track_item(item, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, rate.tick_of(2)), rate).unwrap();
    p.sequence_mut(seq).unwrap().video_tracks[0].items.push(picture);
    s.state.active_sequence = Some(seq);
    s.state.open_sequences = vec![seq];
    s.execute("captions.add", json!({"seconds": 0, "durationSeconds": 0.04, "text": "New captions"})).unwrap();
    let (output, captions) = (dir.path().join("mix.gif"), dir.path().join("mix.srt"));
    std::fs::write(&captions, b"previous captions").unwrap();
    s.execute("file.exportMedia", json!({"path":output,"format":"gif","captionSidecar":"srt","wait":true})).unwrap();
    let progress = &s.jobs.last().unwrap().progress;
    assert!(progress.error.lock().unwrap().is_none());
    assert!(progress.finished.load(std::sync::atomic::Ordering::Acquire));
    let status = progress.status.lock().unwrap().clone();
    assert!(status.starts_with("Done in"), "the exporter's own status stays: {status}");
    assert!(String::from_utf8(std::fs::read(&captions).unwrap()).unwrap().contains("New captions"));
}

#[test]
fn composition_failure_cannot_publish_a_program_still() {
    install();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mix.ecproj");
    std::fs::write(&path, b"first").unwrap();
    let mut s = Session::default();
    let result = s.execute(IMPORT, json!({"path":path,"compositions":[44]})).unwrap();
    let item = ItemId(result["items"][0].as_u64().unwrap());
    let p = Arc::make_mut(&mut s.project);
    let rate = FrameRate::FPS_24;
    let seq = p.new_sequence("Test", SequenceSettings { width: 160, height: 90, frame_rate: rate, ..Default::default() }, 1, 0, None);
    let picture = p.make_track_item(item, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, rate.tick_of(2)), rate).unwrap();
    p.sequence_mut(seq).unwrap().video_tracks[0].items.push(picture);
    s.state.active_sequence = Some(seq);
    s.state.open_sequences = vec![seq];
    let still = dir.path().join("still.png");
    let error = s.execute("file.exportFrame", json!({"target":"program","path":still})).unwrap_err().to_string();
    assert!(error.contains("failed to render"), "{error}");
    assert!(!still.exists(), "an incomplete still is not written");
    assert!(s.media.composition_issues.take().is_none(), "still failures cannot leak into the monitor");
}

#[test]
fn composition_failure_cannot_publish_a_proxy() {
    install();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mix.ecproj");
    std::fs::write(&path, b"first").unwrap();
    let mut s = Session::default();
    let result = s.execute(IMPORT, json!({"path":path,"compositions":[44]})).unwrap();
    let item = ItemId(result["items"][0].as_u64().unwrap());
    let r =
        s.execute("media.createProxies", json!({"items":[item.0],"preset":"prores_proxy_half","destination":dir.path().join("proxies"),"wait":true})).unwrap();
    let job = s.jobs.iter().find(|j| Some(j.id) == r["job"].as_u64()).unwrap_or_else(|| panic!("{r}"));
    let reason = job.progress.error.lock().unwrap().clone().unwrap_or_default();
    assert!(reason.contains("composition failed"), "{reason}");
    assert!(s.project.item(item).unwrap().as_media().unwrap().proxy.is_none(), "a broken proxy is not attached");
    assert!(!std::path::Path::new(r["outputs"][0]["path"].as_str().unwrap()).exists(), "a broken proxy is not kept");
    assert!(s.media.composition_issues.take().is_none(), "proxy failures cannot leak into the monitor");
}

#[test]
fn composition_failure_cannot_publish_a_consolidated_copy() {
    install();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mix.ecproj");
    std::fs::write(&path, b"first").unwrap();
    let mut s = Session::default();
    let result = s.execute(IMPORT, json!({"path":path,"compositions":[44]})).unwrap();
    let item = ItemId(result["items"][0].as_u64().unwrap());
    let p = Arc::make_mut(&mut s.project);
    let rate = FrameRate::FPS_24;
    let seq = p.new_sequence("Test", SequenceSettings { width: 160, height: 90, frame_rate: rate, ..Default::default() }, 1, 0, None);
    let picture = p.make_track_item(item, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, rate.tick_of(2)), rate).unwrap();
    p.sequence_mut(seq).unwrap().video_tracks[0].items.push(picture);
    let dest = dir.path().join("Consolidated");
    let r = s.execute("file.projectManager", json!({"destination":dest,"mode":"consolidate","handles":0,"preset":"prores_proxy_half","wait":true})).unwrap();
    let job = s.jobs.iter().find(|j| Some(j.id) == r["job"].as_u64()).unwrap_or_else(|| panic!("{r}"));
    let reason = job.progress.error.lock().unwrap().clone().unwrap_or_default();
    assert!(reason.contains("composition failed"), "{reason}");
    assert!(!std::path::Path::new(r["files"][0]["to"].as_str().unwrap()).exists(), "a broken copy is not kept");
    assert!(!std::path::Path::new(r["project"].as_str().unwrap()).exists(), "the project is not pointed at it");
    assert!(s.media.composition_issues.take().is_none(), "consolidate failures cannot leak into the monitor");
}

#[test]
fn made_offline_composition_exports_its_slate() {
    install();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("titles.ecproj");
    std::fs::write(&path, b"first").unwrap();
    let mut s = Session::default();
    let result = s.execute(IMPORT, json!({"path":path,"compositions":[41]})).unwrap();
    let item = ItemId(result["items"][0].as_u64().unwrap());
    let p = Arc::make_mut(&mut s.project);
    let rate = FrameRate::FPS_24;
    let seq = p.new_sequence("Test", SequenceSettings { width: 160, height: 90, frame_rate: rate, ..Default::default() }, 1, 0, None);
    let picture = p.make_track_item(item, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, rate.tick_of(2)), rate).unwrap();
    p.sequence_mut(seq).unwrap().video_tracks[0].items.push(picture);
    s.state.active_sequence = Some(seq);
    s.state.open_sequences = vec![seq];
    s.execute("media.makeOffline", json!({"items":[item.0]})).unwrap();
    let output = dir.path().join("titles.gif");
    let result = s.execute("file.exportMedia", json!({"path":output,"format":"gif","wait":true})).unwrap();
    assert_eq!(result["offlineMedia"][0]["status"], "offline", "{result}");
    assert!(output.exists());
}

#[test]
fn shared_project_keeps_composition_identity_through_replace_undo_reopen_and_refresh() {
    install();
    let dir = tmp_dir("composition");
    let file = dir.join("titles.ecproj");
    let path = file.to_str().unwrap();
    std::fs::write(&file, b"first").unwrap();
    let mut s = Session::default();
    let list = s.execute(LIST, json!({"path": path})).unwrap();
    let rows = &list["compositions"];
    assert_eq!(rows[0]["name"], rows[1]["name"]);
    assert_ne!(rows[0]["folder"], rows[1]["folder"]);
    let before = s.project.items.len();
    assert!(s.execute(IMPORT, json!({"path": path, "compositions": [41, 999]})).is_err());
    assert!(s.execute(IMPORT, json!({"path": path, "compositions": [41, 43]})).is_err());
    assert_eq!(s.project.items.len(), before, "invalid batch cannot leave a partial import");
    let result = s.execute(IMPORT, json!({"path": path, "compositions": [41, 42]})).unwrap();
    let a = ItemId(result["items"][0].as_u64().unwrap());
    let b = ItemId(result["items"][1].as_u64().unwrap());
    assert_ne!(width(&s, a), width(&s, b));
    s.execute("edit.undo", json!({})).unwrap();
    assert!(s.project.item(a).is_none() && s.project.item(b).is_none());
    s.execute("edit.redo", json!({})).unwrap();

    let p = Arc::make_mut(&mut s.project);
    let proxy = dir.join("preview.mov");
    std::fs::write(&proxy, b"proxy").unwrap();
    let m = p.item_mut(a).unwrap().as_media_mut().unwrap();
    m.attach_proxy(MediaRef::File { path: proxy.to_string_lossy().into_owned() }, m.last_read.clone());
    let proxy_job = crate::proxies::JobOutput {
        item: a,
        composition: m.interpret.composition,
        path: proxy.to_string_lossy().into_owned(),
        duration: m.info.duration,
        origin: m.last_read.clone().unwrap(),
        reads_opened: 0,
    };
    let started = [(a, path.to_string(), m.info.duration)];
    assert!(crate::proxies::unchanged_since_start(p, &proxy_job, &started));
    let seq = p.new_sequence("Test", SequenceSettings::default(), 1, 1, None);
    let rate = FrameRate::FPS_24;
    let range = TimeRange::new(rate.tick_of(4), rate.tick_of(18));
    let mut clip = p.make_track_item(a, TrackKind::Video, rate.tick_of(7), range, rate).unwrap();
    let spot = Vec2::new(30.0, 20.0);
    clip.effect_mut("motion").unwrap().param_mut("anchor").unwrap().value = ParamValue::Vec2(spot);
    let trims = (clip.id, clip.item, clip.start, clip.duration, clip.source_in);
    p.sequence_mut(seq).unwrap().video_tracks[0].items.push(clip);
    let anchor = |s: &Session| {
        let c = &s.project.sequence(seq).unwrap().video_tracks[0].items[0];
        assert_eq!((c.id, c.item, c.start, c.duration, c.source_in), trims);
        c.effect("motion").unwrap().param("anchor").unwrap().value.as_vec2().unwrap()
    };
    let original = width(&s, a);
    let original_key = s.media.picture_key(&s.project, a);
    s.execute("media.replaceFootage", json!({"item":a.0,"path":path,"composition":42})).unwrap();
    assert!(s.project.item(a).unwrap().as_media().unwrap().proxy.is_none());
    assert!(!crate::proxies::unchanged_since_start(&s.project, &proxy_job, &started), "late proxy belongs to the old composition");
    assert_eq!(width(&s, a), width(&s, b));
    assert_ne!(original_key, s.media.picture_key(&s.project, a));
    assert_eq!(anchor(&s), Vec2::new(spot.x * 2.0, spot.y));
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(anchor(&s), spot);
    assert!(s.project.item(a).unwrap().as_media().unwrap().proxy.is_some());
    assert_eq!(width(&s, a), original, "the same path must reopen the previous composition");

    let project = dir.join("cut.fcproj");
    s.execute("file.save", json!({"path": project})).unwrap();
    let mut reopened = Session::default();
    reopened.execute("file.open", json!({"path":project})).unwrap();
    assert_eq!(width(&reopened, a), original);
    let other = width(&reopened, b);
    reopened.execute("media.refreshChanged", json!({})).unwrap();
    // Both revisions have the same byte count. Give the save a new stamp
    // explicitly so this case also works on coarse timestamp filesystems.
    let modified = file.metadata().unwrap().modified().unwrap();
    std::fs::write(&file, b"saved").unwrap();
    std::fs::File::options().write(true).open(&file).unwrap().set_modified(modified + std::time::Duration::from_secs(10)).unwrap();
    reopened.execute("media.refreshChanged", json!({})).unwrap();
    assert!(reopened.media.cached(a).is_none() && reopened.media.cached(b).is_none());
    assert_ne!(width(&reopened, b), other, "a missing sibling cannot suppress refresh");
    let missing = reopened.execute("media.findMissing", json!({})).unwrap();
    assert_eq!(missing["missing"].as_array().unwrap().len(), 1);
    assert_eq!(missing["missing"][0]["item"], a.0);
    assert_eq!(missing["missing"][0]["composition"], 41);
    assert!(reopened.media.full_res_source(&reopened.project, a, &*reopened.services).unwrap().is_offline_slate());
    let _ = std::fs::remove_dir_all(dir);
}
