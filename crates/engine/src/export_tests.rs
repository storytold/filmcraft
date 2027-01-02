//! M6.5 export parity through engine commands: every built-in preset exports the demo sequence
//! and ffprobe (an external test oracle only) confirms codec / size / rate / bitrate; the user
//! preset library; the export queue (order, cancel, retry, several sequences and ranges); Quick
//! Export; ranges and caption sidecars.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::Session;

#[test]
fn project_names_become_one_export_filename_component() {
    for name in ["../../outside", "/absolute/path", r"C:\\outside", ".."] {
        let safe = crate::export_tools::file_safe(name);
        assert!(!safe.contains(['/', '\\']), "{name:?} became {safe:?}");
        assert_ne!(safe, ".");
        assert_ne!(safe, "..");
    }
}

#[test]
fn hostile_export_ranges_are_rejected_without_panicking() {
    let mut session = demo();
    for params in [
        json!({"range":"custom", "startTime":i64::MIN, "endTime":i64::MAX}),
        json!({"range":"custom", "startTime":-1, "endTime":100}),
        json!({"range":"custom", "startTime":100, "endTime":100}),
    ] {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| session.execute("export.resolve", params)));
        assert!(result.is_ok(), "a hostile export range must not panic");
        assert!(result.unwrap().is_err());
    }
}

/// #1544: an export started without `wait` says where it can be followed: `jobs.list` (not
/// `export.queue.list`, which lists the Export Queue only) and `jobs.cancel` to stop it.
#[test]
fn export_without_wait_says_where_to_poll() {
    let mut s = demo();
    let dir = Scratch::new("poll");
    let r = s
        .execute("file.exportMedia", json!({"path": dir.path("Demo.wav"), "format": "wav", "range": "custom", "startSeconds": 0, "endSeconds": 0.25}))
        .unwrap();
    assert_eq!((r["poll"].as_str(), r["cancel"].as_str()), (Some("jobs.list"), Some("jobs.cancel")), "{r}");
    let job = r["job"].as_u64().unwrap();
    // the job is there to poll, and the Export Queue is not where it is
    let listed = |s: &mut Session| s.execute("jobs.list", json!({})).unwrap().as_array().unwrap().iter().find(|j| j["id"] == job).cloned();
    assert!(listed(&mut s).is_some(), "the job is in jobs.list");
    assert_eq!(s.execute("export.queue.list", json!({})).unwrap()["items"], json!([]));
    for _ in 0..1200 {
        if listed(&mut s).is_some_and(|j| j["finished"] == true) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert_eq!(listed(&mut s).map(|j| j["finished"].clone()), Some(json!(true)), "the export finished");
    // a waited export answers its result instead
    let r = s
        .execute(
            "file.exportMedia",
            json!({"path": dir.path("Demo2.wav"), "format": "wav", "range": "custom", "startSeconds": 0, "endSeconds": 0.25, "wait": true}),
        )
        .unwrap();
    assert!(r.get("poll").is_none() && r["result"].is_object(), "{r}");
}

/// An export reads its own copy of each file, not the source the monitors read: the two would
/// otherwise take turns on one decoder, seeking it between the export's frame and the playhead's
/// (93 % of a 4K60 playback's frames dropped while an export of the same file ran).
#[test]
fn an_export_does_not_read_the_monitors_source() {
    let movie = crate::media_test_util::tmp_dir("export-own-source").join("a.mp4");
    crate::media_test_util::make_movie(&movie, filmcraft_media::DemoScene::Dunes, 64, 36, 12);
    let (mut s, items, seq) = crate::media_test_util::session_with(&[&movie]);
    s.media.clear();
    let dir = Scratch::new("own-source");
    let out = dir.path("a.mp4");
    let r = s.execute("file.exportMedia", json!({"sequence": seq.0, "path": out, "format": "h264", "wait": true})).unwrap();
    assert!(r["result"].is_object(), "{r}");
    assert!(std::fs::metadata(&out).is_ok_and(|m| m.len() > 0));
    assert!(s.media.cached(items[0]).is_none(), "the export opened the monitors' source");
}

/// A scratch directory under the workspace `target/`, removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let d = filmcraft_testkit::workspace_root().join("target").join("export-tests").join(format!("engine-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        Scratch(d)
    }
    fn path(&self, name: &str) -> String {
        self.0.join(name).to_string_lossy().to_string()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn demo() -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s
}

#[test]
fn each_job_reports_the_kind_that_started_it() {
    use filmcraft_media::{Generator, generators::GeneratorSource};
    use filmcraft_project::{Label, SequenceSettings, TrackKind};
    use filmcraft_time::{FrameRate, Tick, TimeRange};
    use std::sync::Arc;

    let dir = Scratch::new("job-kinds");
    let mut s = Session::default();
    s.previews.set_dir(Some(dir.0.join("previews")));
    let rate = FrameRate::FPS_24;
    let mut project = (*s.project).clone();
    let video = crate::demo::add_generator(
        &mut project,
        &s.media,
        GeneratorSource::new(Generator::ColorMatte { color: [0.2, 0.5, 0.8, 1.0] }, 64, 36, rate, rate.tick_of(2)),
        "Matte",
        Label::Iris,
        None,
    );
    let audio = crate::demo::add_generator(
        &mut project,
        &s.media,
        GeneratorSource::new(Generator::Tone { hz: 440.0, db: -12.0 }, 0, 0, rate, rate.tick_of(2)),
        "Tone",
        Label::Iris,
        None,
    );
    let seq = project.new_sequence("Seq", SequenceSettings { width: 64, height: 36, frame_rate: rate, ..Default::default() }, 1, 1, None);
    let range = TimeRange::new(Tick::ZERO, rate.tick_of(2));
    let video_item = project.make_track_item(video, TrackKind::Video, Tick::ZERO, range, rate).unwrap();
    let audio_item = project.make_track_item(audio, TrackKind::Audio, Tick::ZERO, range, rate).unwrap();
    let sequence = project.sequence_mut(seq).unwrap();
    sequence.video_tracks[0].items.push(video_item);
    sequence.audio_tracks[0].items.push(audio_item);
    s.project = Arc::new(project);
    s.state.active_sequence = Some(seq);
    s.state.open_sequences = vec![seq];

    let export = s.execute("file.exportMedia", json!({"path": dir.path("export.wav"), "format": "wav", "wait": true})).unwrap()["job"].as_u64().unwrap();
    let quick = s.execute("export.quick", json!({"preset": "Waveform Audio 48 kHz 16-bit", "path": dir.path("quick.wav"), "wait": true})).unwrap()["job"]
        .as_u64()
        .unwrap();
    let item =
        s.execute("export.queue.add", json!({"preset": "Waveform Audio 48 kHz 16-bit", "path": dir.path("queue.wav")})).unwrap()["added"][0].as_u64().unwrap();
    s.execute("export.queue.start", json!({"wait": true})).unwrap();
    let queued = queue(&mut s).iter().find(|entry| entry["id"] == item).unwrap()["job"].as_u64().unwrap();
    let preview = s.execute("sequence.renderInToOut", json!({"wait": true})).unwrap()["job"].as_u64().unwrap();
    let audio_preview = s.execute("sequence.renderAudio", json!({"wait": true})).unwrap()["job"].as_u64().unwrap();
    let other = s.jobs.iter().map(|j| j.id).max().unwrap() + 1;
    s.jobs.push(crate::Job::new(other, "Other".into(), crate::JobKind::Other));
    let jobs = s.execute("jobs.list", json!({})).unwrap();
    for (id, kind) in [(export, "export"), (quick, "quickExport"), (queued, "queue"), (preview, "preview"), (audio_preview, "audioPreview"), (other, "other")] {
        let job = jobs.as_array().unwrap().iter().find(|job| job["id"] == id).unwrap();
        assert_eq!(job["kind"], kind, "job {id}");
    }
}

#[test]
fn single_frame_in_out_warning_follows_the_selected_range() {
    let mut s = demo();
    for rate in [filmcraft_time::FrameRate::FPS_25, filmcraft_time::FrameRate::FPS_23_976] {
        let seq = s.state.active_sequence.unwrap();
        std::sync::Arc::make_mut(&mut s.project).sequence_mut(seq).unwrap().settings.frame_rate = rate;
        s.execute("markers.markIn", json!({"frame": 12})).unwrap();
        s.execute("markers.markOut", json!({"frame": 12})).unwrap();
        std::sync::Arc::make_mut(&mut s.project).sequence_mut(seq).unwrap().work_area =
            Some(filmcraft_time::TimeRange::new(rate.tick_of(12), rate.frame_duration()));
        for p in [json!({}), json!({"range":null}), json!({"range":"inOut"}), json!({"range":{"mode":"Sequence In/Out"}})] {
            let v = s.execute("export.resolve", p.clone()).unwrap();
            assert_eq!(v["frames"], 1, "{p}: {v}");
            assert_eq!(v["warnings"].as_array().unwrap().len(), 1, "{p}: {v}");
            assert!(v["warnings"][0].as_str().unwrap().contains("range: entire"));
        }
        let custom = json!({"range":"custom", "startFrame":12, "endFrame":13});
        for p in [
            json!({"range":"entire"}),
            json!({"range":"workArea"}),
            custom,
            json!({"startFrame":12, "endFrame":13}),
            json!({"range":{"startFrame":12, "endFrame":13}}),
        ] {
            let v = s.execute("export.resolve", p.clone()).unwrap();
            assert_eq!(v["warnings"], json!([]), "{p}: {v}");
        }
        // Rate conversion does not change the length of the marked sequence range.
        let v = s.execute("export.resolve", json!({"fps":60})).unwrap();
        assert_eq!(v["warnings"].as_array().unwrap().len(), 1);
        s.execute("markers.markOut", json!({"frame":13})).unwrap();
        let v = s.execute("export.resolve", json!({})).unwrap();
        assert_eq!(v["frames"], 2);
        assert_eq!(v["warnings"], json!([]));
    }
    // A one-frame sequence without marks is intentional and must stay quiet.
    let seq = s.state.active_sequence.unwrap();
    let q = std::sync::Arc::make_mut(&mut s.project).sequence_mut(seq).unwrap();
    q.mark_in = None;
    q.mark_out = None;
    q.video_tracks.clear();
    q.audio_tracks.clear();
    let v = s.execute("export.resolve", json!({})).unwrap();
    assert_eq!(v["frames"], 1);
    assert_eq!(v["warnings"], json!([]));
}

#[test]
fn single_frame_in_out_queue_add_retains_warnings_and_ranges() {
    let mut s = demo();
    let dir = Scratch::new("queue-range-warning");
    s.execute("markers.markIn", json!({"frame":12})).unwrap();
    s.execute("markers.markOut", json!({"frame":12})).unwrap();
    let expected = s.execute("export.resolve", json!({})).unwrap()["warnings"].clone();
    let v = s.execute("export.queue.add", json!({"path":dir.path("default.wav"),"format":"wav"})).unwrap();
    assert_eq!(v["warnings"], expected);
    assert_eq!(v["added"].as_array().unwrap().len(), 1);
    assert_eq!(v["items"].as_array().unwrap().len(), 1);
    assert_eq!(v["items"][0]["id"], v["added"][0]);
    assert_eq!(v["items"][0]["status"], "ready");
    assert_eq!(v["items"][0]["range"], Value::Null, "default range is still resolved from the snapshot's marks");
    s.execute("export.queue.clear", json!({"all":true})).unwrap();

    // Each marked range contributes its advisory; later explicit ranges must not overwrite it.
    let ranges = json!(["inOut", {"mode":"inOut"}, {"startFrame":12,"endFrame":13}, "entire"]);
    let v = s.execute("export.queue.add", json!({"path":dir.path("ranges.wav"),"format":"wav","ranges":ranges})).unwrap();
    assert_eq!(v["warnings"], json!([expected[0], expected[0]]));
    assert_eq!(v["added"].as_array().unwrap().len(), 4);
    let items = v["items"].as_array().unwrap();
    assert_eq!(items.len(), 4);
    for (i, range) in ranges.as_array().unwrap().iter().enumerate() {
        let resolved = s.execute("export.resolve", json!({"range":range})).unwrap();
        assert_eq!(items[i]["id"], v["added"][i]);
        assert_eq!(items[i]["range"]["start"], resolved["range"]["start"]);
        assert_eq!(items[i]["range"]["duration"], resolved["range"]["duration"]);
    }
    let quiet = s.execute("export.queue.add", json!({"path":dir.path("custom.wav"),"format":"wav","startFrame":12,"endFrame":13})).unwrap();
    assert_eq!(quiet["warnings"], json!([]), "warnings describe this addition, not previously queued items");
}

/// Two queued exports to one file would overwrite each other: a later one is numbered while the
/// earlier one is ready, encoding or done (in any letter case), and a generated name skips a file
/// that exists. A cancelled item no longer holds its name.
#[test]
fn queue_add_numbers_an_output_another_queued_item_writes() {
    let mut s = demo();
    let dir = Scratch::new("queue-same-path");
    let add = |s: &mut Session, start: f64| {
        s.execute(
            "export.queue.add",
            json!({"path": dir.path("clip.wav"), "format": "wav", "range": "custom", "startSeconds": start, "endSeconds": start + 0.25}),
        )
        .unwrap()
    };
    let paths = |s: &mut Session| -> Vec<String> { queue(s).iter().map(|i| i["path"].as_str().unwrap().to_string()).collect() };
    let first = add(&mut s, 0.0);
    assert_eq!(first["warnings"], json!([]));
    let second = add(&mut s, 1.0);
    assert_eq!(second["warnings"], json!([crate::export_tools::RENAMED_WARNING]));
    add(&mut s, 2.0);
    assert_eq!(paths(&mut s), [dir.path("clip.wav"), dir.path("clip_2.wav"), dir.path("clip_3.wav")]);
    // a cancelled item frees its name
    s.execute("export.queue.cancel", json!({"id": first["added"][0]})).unwrap();
    let again = add(&mut s, 3.0);
    assert_eq!(again["warnings"], json!([]));
    assert_eq!(paths(&mut s)[3], dir.path("clip.wav"));
    // retried, the cancelled item finds its name taken and is numbered
    let retried = s.execute("export.queue.retry", json!({"id": first["added"][0]})).unwrap();
    assert_eq!(retried["warnings"], json!([crate::export_tools::RENAMED_WARNING]));
    assert_eq!(paths(&mut s)[0], dir.path("clip_4.wav"));
    s.execute("export.queue.cancel", json!({"id": first["added"][0]})).unwrap();
    // the queue writes four separate files
    s.execute("export.queue.start", json!({"wait": true})).unwrap();
    for f in ["clip.wav", "clip_2.wav", "clip_3.wav"] {
        assert!(Path::new(&dir.path(f)).exists(), "{f}");
    }
    assert_eq!(queue(&mut s).iter().filter(|i| i["status"] == "done").count(), 3);
    // a finished item still holds its file, in any letter case
    let after = add(&mut s, 4.0);
    assert_eq!(after["warnings"], json!([crate::export_tools::RENAMED_WARNING]));
    let upper = s
        .execute("export.queue.add", json!({"path": dir.path("CLIP.WAV"), "format": "wav", "range": "custom", "startSeconds": 0, "endSeconds": 0.25}))
        .unwrap();
    assert_eq!(upper["warnings"], json!([crate::export_tools::RENAMED_WARNING]));
    let n = queue(&mut s).len();
    assert_eq!(paths(&mut s)[n - 2..], [dir.path("clip_4.wav"), dir.path("CLIP_5.WAV")]);
    s.execute("export.queue.clear", json!({"all": true})).unwrap();
    // a generated name skips a file that is there
    std::fs::write(dir.path("take_2.wav"), b"keep").unwrap();
    for start in [0.0, 1.0] {
        s.execute(
            "export.queue.add",
            json!({"path": dir.path("take.wav"), "format": "wav", "range": "custom", "startSeconds": start, "endSeconds": start + 0.25}),
        )
        .unwrap();
    }
    assert_eq!(paths(&mut s), [dir.path("take.wav"), dir.path("take_3.wav")]);
    s.execute("export.queue.start", json!({"wait": true})).unwrap();
    assert_eq!(std::fs::read(dir.path("take_2.wav")).unwrap(), b"keep");
    s.execute("export.queue.clear", json!({"all": true})).unwrap();
    // several ranges in one add keep their own numbering
    let many = s
        .execute(
            "export.queue.add",
            json!({"path": dir.path("set.wav"), "format": "wav", "ranges": [{"startSeconds": 0, "endSeconds": 0.25}, {"startSeconds": 1, "endSeconds": 1.25}]}),
        )
        .unwrap();
    assert_eq!(many["warnings"], json!([]));
    assert_eq!(paths(&mut s), [dir.path("set.wav"), dir.path("set_2.wav")]);
    // the same file through another way of writing its folder is the same file
    let folder = dir.0.join("renders");
    std::fs::create_dir(&folder).unwrap();
    #[cfg_attr(not(unix), expect(unused_mut, reason = "only Unix adds the link"))]
    let mut forms = vec![folder.join(".")];
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&folder, dir.0.join("link")).unwrap();
        forms.push(dir.0.join("link"));
    }
    let add_to = |s: &mut Session, folder: &Path| s.execute("export.queue.add", json!({"path": folder.join("same.wav"), "format": "wav"})).unwrap();
    assert_eq!(add_to(&mut s, &folder)["warnings"], json!([]));
    for form in &forms {
        let added = add_to(&mut s, form);
        assert_eq!(added["warnings"], json!([crate::export_tools::RENAMED_WARNING]), "{form:?}: {added}");
        assert_ne!(Path::new(paths(&mut s).last().unwrap()).file_name(), Some("same.wav".as_ref()), "{form:?}");
    }
}

/// A generated queue name also skips what the host holds (web files are not on disk) and, for an
/// image sequence, the numbered stills its name would write.
#[test]
fn queue_add_numbering_skips_host_files_and_image_sequence_stills() {
    use std::collections::BTreeSet;
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct HostFiles(Mutex<BTreeSet<String>>);
    impl crate::Services for HostFiles {
        fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
            if self.0.lock().unwrap().contains(path) { Ok(b"keep".to_vec()) } else { Err(std::io::ErrorKind::NotFound.into()) }
        }
        fn write_file(&self, path: &str, _: &[u8]) -> std::io::Result<()> {
            self.0.lock().unwrap().insert(path.to_owned());
            Ok(())
        }
        fn export_in_memory(&self) -> bool {
            true
        }
        fn list_dir(&self, _dir: &str) -> Option<std::io::Result<Vec<String>>> {
            Some(Ok(self.0.lock().unwrap().iter().cloned().collect()))
        }
    }
    // names no file in the working directory has: the native file system is asked too
    let name = |n: &str| format!("queue-host-{}{n}.wav", std::process::id());
    let files = Arc::new(HostFiles::default());
    files.0.lock().unwrap().insert(name("_2"));
    let mut s = Session::new(files.clone());
    s.execute("file.newSequence", json!({"name": "Host", "fps": 25, "width": 16, "height": 16, "video": 0, "audio": 1})).unwrap();
    for _ in 0..2 {
        s.execute("export.queue.add", json!({"path": name(""), "format": "wav", "range": "custom", "startSeconds": 0, "endSeconds": 0.2})).unwrap();
    }
    let paths: Vec<Value> = queue(&mut s).iter().map(|i| i["path"].clone()).collect();
    assert_eq!(paths, [json!(name("")), json!(name("_3"))], "the host's _2 file is kept");
    // a later still the host holds takes a generated image-sequence name too
    let still = |n: &str| format!("queue-host-{}{n}.png", std::process::id());
    files.0.lock().unwrap().insert(still("_2017"));
    for _ in 0..2 {
        s.execute("export.queue.add", json!({"path": still(""), "format": "png", "range": "custom", "startSeconds": 0, "endSeconds": 0.1})).unwrap();
    }
    let paths: Vec<Value> = queue(&mut s).iter().map(|i| i["path"].clone()).collect();
    assert_eq!(paths[2..], [json!(still("")), json!(still("_3"))], "the host's _2017 still is kept");

    let mut s = demo();
    let dir = Scratch::new("queue-still-names");
    // `still_2.png` would start with still_2000.png, which is there
    std::fs::write(dir.path("still_2000.png"), b"keep").unwrap();
    for _ in 0..2 {
        s.execute("export.queue.add", json!({"path": dir.path("still.png"), "format": "png", "range": "custom", "startSeconds": 0, "endSeconds": 0.1}))
            .unwrap();
    }
    let paths: Vec<String> = queue(&mut s).iter().map(|i| i["path"].as_str().unwrap().to_string()).collect();
    assert_eq!(paths, [dir.path("still.png"), dir.path("still_3.png")]);
    // only a later still of a name is there (the first one was deleted): the name is still taken
    s.execute("export.queue.clear", json!({"all": true})).unwrap();
    std::fs::write(dir.path("shot_2017.png"), b"keep").unwrap();
    for _ in 0..2 {
        s.execute("export.queue.add", json!({"path": dir.path("shot.png"), "format": "png", "range": "custom", "startSeconds": 0, "endSeconds": 0.1})).unwrap();
    }
    let paths: Vec<String> = queue(&mut s).iter().map(|i| i["path"].as_str().unwrap().to_string()).collect();
    assert_eq!(paths, [dir.path("shot.png"), dir.path("shot_3.png")]);
    // still.png over 1001+ frames writes still0000.png, which a 1-frame still0.png writes too
    s.execute("export.queue.clear", json!({"all": true})).unwrap();
    let long =
        s.execute("export.queue.add", json!({"path": dir.path("long.png"), "format": "png", "range": "custom", "startFrame": 0, "endFrame": 1100})).unwrap();
    assert_eq!(long["warnings"], json!([]));
    let one =
        s.execute("export.queue.add", json!({"path": dir.path("long0.png"), "format": "png", "range": "custom", "startFrame": 0, "endFrame": 1})).unwrap();
    assert_eq!(one["warnings"], json!([crate::export_tools::RENAMED_WARNING]));
    let three =
        s.execute("export.queue.add", json!({"path": dir.path("other0.png"), "format": "png", "range": "custom", "startFrame": 0, "endFrame": 1})).unwrap();
    assert_eq!(three["warnings"], json!([]), "a still no queued sequence writes");
    let paths: Vec<String> = queue(&mut s).iter().map(|i| i["path"].as_str().unwrap().to_string()).collect();
    assert_eq!(paths, [dir.path("long.png"), dir.path("long0_2.png"), dir.path("other0.png")]);
    let frames =
        s.execute("export.resolve", json!({"path": dir.path("long.png"), "format": "png", "range": "custom", "startFrame": 0, "endFrame": 1100})).unwrap();
    assert!(frames["frames"].as_u64().unwrap() > 1000, "the long one has 4-digit frame numbers: {}", frames["frames"]);
}

#[test]
fn single_frame_in_out_exports_warn_without_changing_the_output() {
    let mut s = demo();
    let dir = Scratch::new("single-frame-warning");
    s.execute("markers.markIn", json!({"frame":12})).unwrap();
    s.execute("markers.markOut", json!({"frame":12})).unwrap();
    for wait in [true, false] {
        let path = dir.path(&format!("marked-{wait}.wav"));
        let v = s.execute("file.exportMedia", json!({"path":path,"format":"wav","wait":wait})).unwrap();
        assert_eq!(v["warnings"].as_array().unwrap().len(), 1);
        if !wait {
            let job = s.jobs.iter().find(|j| Some(j.id) == v["job"].as_u64()).unwrap();
            let start = std::time::Instant::now();
            while !job.progress.finished.load(std::sync::atomic::Ordering::Relaxed) {
                assert!(start.elapsed() < std::time::Duration::from_secs(30));
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
        let explicit = dir.path(&format!("explicit-{wait}.wav"));
        let v = s.execute("file.exportMedia", json!({"path":explicit,"format":"wav","wait":true,"startFrame":12,"endFrame":13})).unwrap();
        assert_eq!(v["warnings"], json!([]));
        assert_eq!(std::fs::read(path).unwrap(), std::fs::read(explicit).unwrap());
    }
}

#[test]
fn export_integer_parameters_cannot_wrap_or_overflow() {
    let mut s = demo();
    for name in ["bitrateKbps", "maxBitrateKbps", "keyframeDistance"] {
        for value in [json!(-1), json!(1.5), json!(u64::from(u32::MAX) + 1)] {
            let mut params = json!({});
            params[name] = value;
            assert!(s.execute("export.resolve", params).is_err(), "{name}");
        }
    }
    assert!(s.execute("export.resolve", json!({"bitrateKbps":u32::MAX})).is_ok());
    assert!(s.execute("export.resolve", json!({"bitrateKbps":8000.0, "keyframeDistance":48.0})).is_ok(), "integer-valued floats are integers");
}

/// The flat `h264Profile` / `h264IntraOnly` parameters (and the same keys in `settings`) choose
/// High 10 and all-intra; a profile that does not exist is an error (#1221).
#[test]
fn h264_profile_and_intra_parameters() {
    let mut s = demo();
    let r = s.execute("export.resolve", json!({"format": "h264", "h264Profile": "high10", "h264IntraOnly": true})).unwrap();
    assert_eq!((r["settings"]["h264Profile"].as_str(), r["settings"]["h264IntraOnly"].as_bool()), (Some("high10"), Some(true)));
    let r = s.execute("export.resolve", json!({"format": "h264", "settings": {"h264Profile": "high10"}})).unwrap();
    assert_eq!(r["settings"]["h264Profile"], "high10");
    assert_eq!(r["settings"]["h264IntraOnly"], false);
    for bad in [json!({"h264Profile": "high12"}), json!({"settings": {"h264Profile": "high444"}})] {
        assert!(s.execute("export.resolve", bad.clone()).is_err(), "{bad}");
    }
}

#[test]
fn wav_resolve_honours_explicit_sample_rates() {
    let mut s = demo();
    for rate in [4000, 192_000, 192_001, 200_000, 352_800, 384_000] {
        let result = s.execute("export.resolve", json!({"format":"wav", "settings":{"audio":{"sample_rate":rate}}})).unwrap();
        assert_eq!(result["settings"]["audio"]["sample_rate"], rate);
        assert_eq!(result["output"]["sampleRate"], rate);
    }
    let result = s.execute("export.resolve", json!({"format":"wav", "settings":{"audio":{"sample_rate":null}}})).unwrap();
    assert_eq!(result["output"]["sampleRate"], 48_000);
    for rate in [0, 384_001] {
        assert!(s.execute("export.resolve", json!({"format":"wav", "settings":{"audio":{"sample_rate":rate}}})).is_err());
    }
}

#[test]
fn nested_camel_case_settings_are_honoured() {
    let mut s = demo();
    let camel = json!({"audio":{"sampleRate":96000}, "effects":{"loudness":{"enabled":true, "targetLufs":-16}}});
    let snake = json!({"audio":{"sample_rate":96000}, "effects":{"loudness":{"enabled":true, "target_lufs":-16}}});
    let camel = s.execute("export.resolve", json!({"format":"wav", "settings":camel})).unwrap();
    let snake = s.execute("export.resolve", json!({"format":"wav", "settings":snake})).unwrap();
    assert_eq!(camel["output"]["sampleRate"], 96000);
    assert_eq!(camel["settings"]["audio"]["sample_rate"], 96000);
    assert_eq!(camel["settings"]["effects"]["loudness"]["target_lufs"], -16.0);
    assert_eq!(camel["settings"], snake["settings"]);
}

fn probe(path: &str) -> Option<Value> {
    let ffprobe = filmcraft_testkit::ffprobe_or_skip("export presets")?;
    let out = std::process::Command::new(ffprobe).args(["-v", "error", "-of", "json", "-show_format", "-show_streams", path]).output().unwrap();
    assert!(out.status.success(), "{path}: {}", String::from_utf8_lossy(&out.stderr));
    Some(serde_json::from_slice(&out.stdout).unwrap())
}

fn stream<'a>(j: &'a Value, kind: &str) -> Option<&'a Value> {
    j["streams"].as_array().unwrap().iter().find(|s| s["codec_type"] == kind)
}

fn num(v: &Value) -> f64 {
    v.as_str().and_then(|s| s.parse().ok()).or_else(|| v.as_f64()).unwrap_or(f64::NAN)
}

fn files_in(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
    v.sort();
    v
}

/// An image sequence writes numbered stills, never the path it is given: `file.exportMedia`, its
/// job's result and `export.quick` name the first still as `path`, and the last as `lastPath`, and
/// both exist (#4009). `export.resolve` answers the same names. A single file keeps its path and has no `lastPath`.
#[test]
fn an_image_sequence_reports_the_stills_it_wrote() {
    let mut s = demo();
    let dir = Scratch::new("sequence-path");
    let asked = dir.0.join("a.png");
    let p = json!({"path": asked.to_string_lossy(), "format": "png", "range": "custom", "startSeconds": 0, "endSeconds": 0.1, "scale": 0.125, "wait": true});
    let resolved = s.execute("export.resolve", p.clone()).unwrap();
    let frames = resolved["frames"].as_u64().unwrap();
    let v = s.execute("file.exportMedia", p).unwrap();
    for key in ["path", "lastPath", "basePath"] {
        assert_eq!(resolved[key], v[key], "export.resolve names the same {key}: {resolved}");
    }
    let (first, last) = (v["path"].as_str().unwrap(), v["lastPath"].as_str().unwrap());
    assert!(first.ends_with("a000.png") && last.ends_with(&format!("a{:03}.png", frames - 1)), "{v}");
    assert!(Path::new(first).exists() && Path::new(last).exists() && !asked.exists(), "{v}");
    assert_eq!(v["result"]["path"], v["path"], "{v}");
    assert_eq!(v["basePath"], json!(asked.to_string_lossy()), "the name the stills are numbered from: {v}");
    assert_eq!(files_in(&dir.0).len() as u64, frames);

    let quick = dir.0.join("q.png");
    let p = json!({"preset": "PNG Sequence", "path": quick.to_string_lossy(), "range": "custom", "startSeconds": 0, "endSeconds": 0.1, "wait": true});
    let v = s.execute("export.quick", p).unwrap();
    assert!(v["path"].as_str().is_some_and(|f| f.ends_with("q000.png") && Path::new(f).exists()), "{v}");
    assert!(v["lastPath"].as_str().is_some_and(|f| Path::new(f).exists()), "{v}");

    let wav = dir.0.join("b.wav");
    let p = json!({"path": wav.to_string_lossy(), "format": "wav", "range": "custom", "startSeconds": 0, "endSeconds": 0.1, "wait": true});
    let v = s.execute("file.exportMedia", p).unwrap();
    assert_eq!(v["path"], json!(wav.to_string_lossy()), "{v}");
    assert!(v.get("lastPath").is_none() && v.get("basePath").is_none() && wav.exists(), "{v}");
}

/// Every built-in preset: 1.0 to 1.08 s of the demo sequence (three frames at 23.976) exported
/// with `file.exportMedia {preset}`; ffprobe checks container, codec, profile, frame size, frame
/// rate and audio format, and the data rate where the codec fixes it. Three frames are enough for
/// all of these, and each extra frame costs a 4K H.264 encode in five presets.
#[test]
fn every_builtin_preset_exports_and_ffprobe_confirms() {
    let mut session = demo();
    let presets = session.execute("export.presets.list", json!({})).unwrap()["presets"].as_array().unwrap().clone();
    assert!(presets.len() >= 24);
    let directory = Scratch::new("presets");
    for preset in &presets {
        verify_builtin_preset(&mut session, &directory, preset, 1.0, 1.08);
    }
}

fn verify_builtin_preset(session: &mut Session, directory: &Scratch, preset: &Value, start: f64, end: f64) {
    let name = preset["name"].as_str().unwrap();
    let subdirectory = directory.0.join(format!("p{}", filmcraft_export::presets::preset_key(name)));
    std::fs::create_dir_all(&subdirectory).unwrap();
    let path = subdirectory.join("Demo").to_string_lossy().to_string();
    let params = json!({"preset": name, "path": path, "range": "custom", "startSeconds": start, "endSeconds": end, "wait": true});
    let frames = session.execute("export.resolve", params.clone()).unwrap()["frames"].as_u64().unwrap();
    let result = session.execute("file.exportMedia", params).unwrap_or_else(|error| panic!("{name}: {error}"));
    let output = result["path"].as_str().unwrap().to_string();
    let settings = session.execute("export.presets.get", json!({"name": name})).unwrap()["settings"].clone();
    let format = settings["format"].as_str().unwrap();
    let (width, height) = frame_size(&settings);

    if is_image_sequence(format) {
        verify_image_sequence(name, format, &output, &subdirectory, frames, width, height);
        return;
    }
    assert!(Path::new(&output).exists(), "{name}: {output}");
    let Some(probe_result) = probe(&output) else { return };
    let format_name = probe_result["format"]["format_name"].as_str().unwrap();
    if verify_audio_preset(name, format, &settings, &probe_result, start, end)
        || verify_special_preset(name, format, format_name, &output, &probe_result, start, end)
    {
        return;
    }
    verify_video_preset(name, format, format_name, &settings, &probe_result, width, height);
}

fn frame_size(settings: &Value) -> (u64, u64) {
    match settings["frameSize"].as_array() {
        Some(size) => (size[0].as_u64().unwrap(), size[1].as_u64().unwrap()),
        None => (1920, 1080),
    }
}

fn is_image_sequence(format: &str) -> bool {
    matches!(format, "png" | "tiff" | "bmp" | "jpg" | "tga" | "dpx" | "exr")
}

fn verify_image_sequence(name: &str, format: &str, output: &str, directory: &Path, frames: u64, width: u64, height: u64) {
    let files = files_in(directory);
    let extension = Path::new(output).extension().unwrap().to_string_lossy().to_string();
    assert_eq!(frames, 3, "frames 23..=25 at 23.976 fps");
    let wanted: Vec<String> = (0..frames).map(|index| format!("Demo{index:03}.{extension}")).collect();
    assert_eq!(files, wanted, "{name}");
    if let Some(probe_result) = probe(&directory.join(&wanted[0]).to_string_lossy()) {
        let video = stream(&probe_result, "video").unwrap();
        let codec = match format {
            "png" => "png",
            "tiff" => "tiff",
            "jpg" => "mjpeg",
            "tga" => "targa",
            "dpx" => "dpx",
            "exr" => "exr",
            _ => "bmp",
        };
        assert_eq!(video["codec_name"], codec, "{name}");
        assert_eq!((video["width"].as_u64().unwrap(), video["height"].as_u64().unwrap()), (width, height), "{name}");
    }
}

fn verify_audio_preset(name: &str, format: &str, settings: &Value, probe_result: &Value, start: f64, end: f64) -> bool {
    match format {
        "wav" | "aiff" | "flac" => {
            let audio = stream(probe_result, "audio").unwrap();
            let bits = settings["audio"]["bits"].as_u64().unwrap();
            let codec = match (format, bits) {
                ("flac", _) => "flac",
                ("wav", 24) => "pcm_s24le",
                ("wav", _) => "pcm_s16le",
                (_, 24) => "pcm_s24be",
                _ => "pcm_s16be",
            };
            assert_eq!(audio["codec_name"], codec, "{name}");
            assert_eq!(audio["sample_rate"], "48000", "{name}");
            assert_eq!(audio["channels"], 2, "{name}");
            assert!((num(&probe_result["format"]["duration"]) - (end - start)).abs() < 0.01, "{name}: {}", probe_result["format"]["duration"]);
            true
        }
        _ => false,
    }
}

fn verify_special_preset(name: &str, format: &str, format_name: &str, output: &str, probe_result: &Value, start: f64, end: f64) -> bool {
    match format {
        "aac" => verify_aac_preset(name, format_name, output, probe_result, start, end),
        "mp3" => verify_mp3_preset(name, format_name, output, probe_result, start, end),
        "gif" => verify_gif_preset(probe_result),
        "mxf-opatom" => verify_opatom_preset(name, format_name, output, probe_result),
        _ => false,
    }
}

fn verify_aac_preset(name: &str, format_name: &str, output: &str, probe_result: &Value, start: f64, end: f64) -> bool {
    assert!(output.ends_with(".m4a"), "{name}: {output}");
    assert!(format_name.contains("m4a"), "{name}: {format_name}");
    assert_eq!(probe_result["streams"].as_array().unwrap().len(), 1, "{name}");
    let audio = stream(probe_result, "audio").unwrap();
    assert_eq!((audio["codec_name"].as_str(), audio["sample_rate"].as_str(), audio["channels"].as_u64()), (Some("aac"), Some("48000"), Some(2)), "{name}");
    assert!((num(&probe_result["format"]["duration"]) - (end - start)).abs() < 0.03, "{name}: {}", probe_result["format"]["duration"]);
    true
}

fn verify_mp3_preset(name: &str, format_name: &str, output: &str, probe_result: &Value, start: f64, end: f64) -> bool {
    // MP3: a plain Layer III stream, sound only, as long as the range plus the encoder
    // delay (1057 samples) rounded up to whole 1152-sample frames
    assert!(output.ends_with(".mp3"), "{name}: {output}");
    assert_eq!(format_name, "mp3", "{name}");
    assert_eq!(probe_result["streams"].as_array().unwrap().len(), 1, "{name}");
    let audio = stream(probe_result, "audio").unwrap();
    assert_eq!((audio["codec_name"].as_str(), audio["sample_rate"].as_str(), audio["channels"].as_u64()), (Some("mp3"), Some("48000"), Some(2)), "{name}");
    let excess = num(&probe_result["format"]["duration"]) - (end - start);
    assert!((0.0..0.06).contains(&excess), "{name}: {}", probe_result["format"]["duration"]);
    true
}

fn verify_gif_preset(probe_result: &Value) -> bool {
    let video = stream(probe_result, "video").unwrap();
    assert_eq!(video["codec_name"], "gif");
    assert_eq!((video["width"].as_u64().unwrap(), video["height"].as_u64().unwrap()), (640, 360));
    true
}

fn verify_opatom_preset(name: &str, format_name: &str, output: &str, probe_result: &Value) -> bool {
    assert_eq!(format_name, "mxf", "{name}");
    assert_eq!(probe_result["streams"].as_array().unwrap().len(), 1, "{name}");
    assert_eq!(stream(probe_result, "video").unwrap()["codec_name"], "dnxhd", "{name}");
    for channel in 1..=2 {
        let audio_probe = probe(&format!("{}_A{channel}.mxf", output.trim_end_matches(".mxf"))).unwrap();
        let audio = stream(&audio_probe, "audio").unwrap();
        assert_eq!((audio["codec_name"].as_str(), audio["channels"].as_u64()), (Some("pcm_s24le"), Some(1)), "{name} A{channel}");
    }
    true
}

fn verify_video_preset(name: &str, format: &str, format_name: &str, settings: &Value, probe_result: &Value, width: u64, height: u64) {
    let video = stream(probe_result, "video").unwrap_or_else(|| panic!("{name}: no video"));
    assert_eq!((video["width"].as_u64().unwrap(), video["height"].as_u64().unwrap()), (width, height), "{name}");
    assert_eq!(video["r_frame_rate"], "24000/1001", "{name}");
    let audio = stream(probe_result, "audio").unwrap_or_else(|| panic!("{name}: no audio"));
    assert_eq!(audio["sample_rate"], "48000", "{name}");
    assert_eq!(audio["channels"], 2, "{name}");
    let video_bitrate = num(&video["bit_rate"]) / 1e6;
    let pixel_rate = (width * height) as f64 / (1920.0 * 1080.0) * (24000.0 / 1001.0) / 29.97;
    match format {
        "h264" => verify_h264_preset(name, format_name, settings, video, audio),
        "prores" => verify_prores_preset(name, settings, video, audio, video_bitrate, pixel_rate, format_name),
        "dnxhr" => verify_dnx_preset(name, settings, video, audio, video_bitrate, pixel_rate),
        "apv" => verify_apv_preset(name, settings, video, audio, format_name),
        "uncompressed" => verify_uncompressed_preset(name, settings, video, audio, format_name),
        "mxf-op1a" => verify_op1a_preset(name, settings, video, audio, format_name),
        other => panic!("{name}: unexpected format {other}"),
    }
}

fn verify_uncompressed_preset(name: &str, settings: &Value, video: &Value, audio: &Value, format_name: &str) {
    assert!(format_name.contains("mov"), "{name}: {format_name}");
    let expected = match settings["uncompressedPixelFormat"].as_str().unwrap_or("uyvy8") {
        "v210" => "v210",
        "rgb24" => "rawvideo",
        _ => "rawvideo",
    };
    // ffmpeg names 2vuy and raw RGB both `rawvideo`; the pixel format says which
    let pix = video["pix_fmt"].as_str().unwrap_or("");
    match settings["uncompressedPixelFormat"].as_str().unwrap_or("uyvy8") {
        "v210" => assert_eq!(video["codec_name"], "v210", "{name}"),
        "rgb24" => assert_eq!(pix, "rgb24", "{name}: {pix}"),
        _ => assert_eq!(pix, "uyvy422", "{name}: {pix}"),
    }
    let _ = expected;
    assert_eq!(audio["codec_name"], "pcm_s24le", "{name}");
}

fn verify_h264_preset(name: &str, format_name: &str, settings: &Value, video: &Value, audio: &Value) {
    assert!(format_name.contains("mp4"), "{name}: {format_name}");
    assert_eq!(video["codec_name"], "h264", "{name}");
    let (profile, pix) = match (settings["h264Profile"].as_str(), settings["h264IntraOnly"].as_bool().unwrap_or(false)) {
        (Some("high10"), true) => ("High 10 Intra", "yuv420p10le"),
        (Some("high10"), false) => ("High 10", "yuv420p10le"),
        _ => ("High", "yuv420p"),
    };
    assert_eq!(video["profile"], profile, "{name}");
    assert_eq!(video["pix_fmt"], pix, "{name}");
    assert_eq!(audio["codec_name"], "aac", "{name}");
    assert!((num(&audio["bit_rate"]) / 1000.0 - 320.0).abs() < 80.0, "{name}: AAC {}", audio["bit_rate"]);
}

fn verify_prores_preset(name: &str, settings: &Value, video: &Value, audio: &Value, bitrate: f64, pixel_rate: f64, format_name: &str) {
    assert!(format_name.contains("mov"), "{name}: {format_name}");
    assert_eq!(video["codec_name"], "prores", "{name}");
    let (profile, nominal_mbps) = match settings["proresProfile"].as_str().unwrap() {
        "proxy" => ("Proxy", 45.0),
        "lt" => ("LT", 102.0),
        "standard" => ("Standard", 147.0),
        "4444" => ("4444", 330.0),
        "4444xq" => ("XQ", 500.0),
        _ => ("HQ", 220.0),
    };
    assert_eq!(video["profile"], profile, "{name}");
    if matches!(profile, "4444" | "XQ") {
        let pixel_format = video["pix_fmt"].as_str().unwrap_or_default();
        let alpha = settings["alpha"].as_bool().unwrap_or(false);
        assert!(pixel_format.contains("444") && pixel_format.starts_with("yuva") == alpha, "{name}: {pixel_format}");
    }
    assert!(bitrate <= nominal_mbps * pixel_rate * 1.5, "{name}: {bitrate:.1} Mb/s vs nominal {:.1}", nominal_mbps * pixel_rate);
    assert_eq!(audio["codec_name"], "pcm_s24le", "{name}");
}

fn verify_dnx_preset(name: &str, settings: &Value, video: &Value, audio: &Value, bitrate: f64, pixel_rate: f64) {
    assert_eq!(video["codec_name"], "dnxhd", "{name}");
    let profile = settings["dnxProfile"].as_str().unwrap().to_ascii_uppercase();
    assert_eq!(video["profile"], format!("DNXHR {profile}"), "{name}");
    let nominal_mbps = match profile.as_str() {
        "LB" => 45.0,
        "SQ" => 145.0,
        _ => 220.0,
    };
    assert!((bitrate / (nominal_mbps * pixel_rate) - 1.0).abs() < 0.25, "{name}: {bitrate:.1} Mb/s vs nominal {:.1}", nominal_mbps * pixel_rate);
    assert_eq!(audio["codec_name"], "pcm_s24le", "{name}");
}

fn verify_apv_preset(name: &str, settings: &Value, video: &Value, audio: &Value, format_name: &str) {
    assert!(format_name.contains("mov"), "{name}: {format_name}");
    assert_eq!(video["codec_name"], "apv", "{name}");
    let profile = settings["apvProfile"].as_str().unwrap();
    let expected = match profile {
        "422-10" => "33",
        "422-12" => "44",
        "444-10" => "55",
        "444-12" => "66",
        "4444-10" => "77",
        "4444-12" => "88",
        "400-10" => "99",
        other => other,
    };
    let actual = video["profile"].as_str().unwrap_or("");
    assert!(actual == profile || actual == expected, "{name}: profile {actual} != {profile} ({expected})");
    assert_eq!(audio["codec_name"], "pcm_s24le", "{name}");
}

fn verify_op1a_preset(name: &str, settings: &Value, video: &Value, audio: &Value, format_name: &str) {
    assert_eq!(format_name, "mxf", "{name}");
    let codec = match settings["mxfVideoCodec"].as_str().unwrap() {
        "proRes" => "prores",
        "h264" => "h264",
        _ => "dnxhd",
    };
    assert_eq!(video["codec_name"], codec, "{name}");
    assert_eq!(audio["codec_name"], "pcm_s24le", "{name}");
}

#[test]
fn aac_audio_keeps_a_dot_aac_path_as_adts_and_adds_m4a_otherwise() {
    let mut s = demo();
    let dir = Scratch::new("aac-audio");
    let range = json!({"range": "custom", "startSeconds": 1.0, "endSeconds": 1.25, "wait": true, "format": "aac"});
    let run = |s: &mut Session, path: String| {
        let mut p = range.clone();
        p["path"] = json!(path);
        s.execute("file.exportMedia", p).unwrap()["path"].as_str().unwrap().to_string()
    };
    let adts = run(&mut s, dir.path("Mix.aac"));
    assert!(adts.ends_with("Mix.aac"), "{adts}");
    let b = std::fs::read(&adts).unwrap();
    assert_eq!((b[0], b[1]), (0xFF, 0xF1), "an ADTS header");
    let m4a = run(&mut s, dir.path("Mix"));
    assert!(m4a.ends_with("Mix.m4a"), "{m4a}");
    assert_eq!(&std::fs::read(&m4a).unwrap()[4..8], b"ftyp");
}

/// H.264 bitrate control over one second of the demo: the adaptive Match Source preset targets
/// width × height × fps × bpp, the 1080p delivery presets their fixed targets; ffprobe's measured
/// video bitrate stays within the VBR maximum and close to the target. 0.5 to 1.5 s holds the
/// second half of the one-second fade in from black, where every frame changes and each preset
/// spends its whole budget; the shot after it is simple enough that both 1080p presets land at the
/// same bitrate, far under their targets.
#[test]
fn h264_presets_hit_their_bitrates() {
    let mut s = demo();
    let dir = Scratch::new("bitrate");
    for (preset, target_kbps, max_kbps) in [
        ("Match Source – Adaptive High Bitrate", 1920.0 * 1080.0 * (24000.0 / 1001.0) * 0.2 / 1000.0, 1.5),
        ("YouTube 1080p Full HD", 16_000.0, 20.0 / 16.0),
        ("Vimeo 1080p Full HD", 18_000.0, 24.0 / 18.0),
    ] {
        let path = dir.path(&format!("{}.mp4", filmcraft_export::presets::preset_key(preset)));
        s.execute(
            "file.exportMedia",
            json!({"preset": preset, "path": path, "range": "custom", "startSeconds": 0.5, "endSeconds": 1.5, "audio": false, "wait": true}),
        )
        .unwrap();
        let Some(j) = probe(&path) else { return };
        let v = stream(&j, "video").unwrap();
        let kbps = num(&v["bit_rate"]) / 1000.0;
        eprintln!("{preset}: {kbps:.0} kbps (target {target_kbps:.0})");
        assert!(kbps <= target_kbps * max_kbps * 1.1, "{preset}: {kbps:.0} kbps over the maximum");
        assert!(kbps >= target_kbps * 0.5, "{preset}: {kbps:.0} kbps far under the target {target_kbps:.0}");
    }
}

#[test]
fn user_presets_persist_with_favourites_import_and_export() {
    let dir = Scratch::new("library");
    let mut s = demo();
    s.export_presets.set_dir(&dir.0);
    // a custom preset from a built-in plus overrides
    s.execute(
        "export.presets.save",
        json!({"name": "Review 720p", "from": "YouTube 1080p Full HD", "width": 1280, "height": 720, "bitrateKbps": 5000, "description": "client review"}),
    )
    .unwrap();
    let got = s.execute("export.presets.get", json!({"name": "review 720P"})).unwrap();
    assert_eq!(got["builtin"], false);
    assert_eq!(got["settings"]["frameSize"], json!([1280, 720]));
    assert_eq!(got["settings"]["bitrateKbps"], 5000);
    assert!(s.execute("export.presets.save", json!({"name": "YouTube 1080p Full HD"})).is_err(), "built-in names are reserved");
    assert!(s.execute("export.presets.delete", json!({"name": "Apple ProRes 422 HQ"})).is_err(), "built-ins cannot be deleted");
    // favourites
    s.execute("export.presets.favorite", json!({"name": "Apple ProRes 422 HQ"})).unwrap();
    s.execute("export.presets.favorite", json!({"name": "Review 720p", "favorite": true})).unwrap();
    let favs = s.execute("export.presets.list", json!({"favorites": true})).unwrap()["presets"].as_array().unwrap().len();
    assert_eq!(favs, 2);
    let hits = s.execute("export.presets.list", json!({"query": "prores"})).unwrap()["presets"].as_array().unwrap().len();
    assert_eq!(hits, 8, "seven QuickTime ProRes presets and MXF OP1a ProRes 422 HQ");
    // #1371: the query also matches the format id and the normalised label
    let h264_only = s.execute("export.presets.list", json!({"format": "h264"})).unwrap()["presets"].as_array().unwrap().len();
    let mut count = |q: &str| s.execute("export.presets.list", json!({"query": q})).unwrap()["presets"].as_array().unwrap().len();
    assert!(count("h264") > 0, "format id `h264` finds the H.264 presets");
    assert!(count("h264") >= h264_only, "every h264 preset is found by its format id");
    assert_eq!(count("h.264"), count("H.264"));
    assert!(count("h.264") >= h264_only);
    // persisted: a fresh session with the same data directory sees both
    let mut s2 = demo();
    s2.export_presets.set_dir(&dir.0);
    assert!(s2.export_presets.find("Review 720p").is_some());
    assert!(s2.export_presets.is_favorite("Apple ProRes 422 HQ"));
    // export → delete → import
    let file = dir.path("mine.json");
    s2.execute("export.presets.export", json!({"path": file, "names": ["Review 720p"]})).unwrap();
    s2.execute("export.presets.delete", json!({"name": "Review 720p"})).unwrap();
    assert!(s2.export_presets.find("Review 720p").is_none());
    let imp = s2.execute("export.presets.import", json!({"path": file})).unwrap();
    assert_eq!(imp["imported"], json!(["Review 720p"]));
    // and it exports
    let out = dir.path("review.mp4");
    s2.execute("file.exportMedia", json!({"preset": "Review 720p", "path": out, "range": "custom", "startSeconds": 0, "endSeconds": 0.25, "wait": true}))
        .unwrap();
    if let Some(j) = probe(&out) {
        assert_eq!(stream(&j, "video").unwrap()["width"], 1280);
    }
    assert!(s2.execute("export.presets.import", json!({"path": dir.path("missing.json")})).is_err());
}

fn queue(s: &mut Session) -> Vec<Value> {
    s.execute("export.queue.list", json!({})).unwrap()["items"].as_array().unwrap().clone()
}

#[test]
fn timeline_subclips_in_a_bin_export_their_own_audio_ranges() {
    let dir = Scratch(crate::media_test_util::tmp_dir("bin-audio"));
    let input = dir.path("Shot.wav");
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"fps": 24})).unwrap();
    let rate = s.sequence_rate();
    let cut = rate.tick_of(4);
    let end = rate.tick_of(10);
    let samples_at = |time: filmcraft_time::Tick| (time.seconds() * 48_000.0).round() as usize;
    // Original mono fixture: the part before the cut is quieter than the part after it.
    let mut samples = vec![0.5; samples_at(end)];
    samples[..samples_at(cut)].fill(0.125);
    let original = filmcraft_export::write_wav(&samples, 1, 48_000, filmcraft_export::SampleFormat::Int16).unwrap();
    std::fs::write(&input, &original).unwrap();
    let source = s.execute("file.import", json!({"paths": [input]})).unwrap()["items"][0].as_u64().unwrap();
    s.execute("timeline.place", json!({"item": source, "audioTrack": "A1", "frame": 0})).unwrap();
    s.execute("timeline.razor", json!({"frame": 4})).unwrap();
    let clips: Vec<_> = s.active_sequence().unwrap().audio_tracks[0].items.iter().map(|clip| clip.id.0).collect();
    assert_eq!(clips.len(), 2);
    let subclips: Vec<_> =
        clips.iter().map(|clip| s.execute("clip.makeSubclip", json!({"clip": clip, "name": "Shot"})).unwrap()["item"].as_u64().unwrap()).collect();
    let bin = s.execute("file.newBinFromSelection", json!({"items": subclips, "name": "Shots"})).unwrap()["bin"].clone();
    s.execute("sequence.close", json!({})).unwrap();
    let project = s.project.clone();
    let revision = s.revision;
    let undo = s.history.undo.len();

    let added = s.execute("export.queue.addBin", json!({"bin": bin, "path": dir.0, "preset": "Waveform Audio 48 kHz 16-bit"})).unwrap();
    assert_eq!(added["added"].as_array().unwrap().len(), subclips.len());
    assert!(std::sync::Arc::ptr_eq(&s.project, &project));
    assert_eq!((s.revision, s.history.undo.len(), s.state.active_sequence), (revision, undo, None));
    assert!(added["items"].as_array().unwrap().iter().all(|item| item["status"] == "ready"));
    s.execute("clip.editSubclip", json!({"item": subclips[1], "start": 0, "end": cut.0})).unwrap();
    let ran = s.execute("export.queue.start", json!({"wait": true})).unwrap();
    let items = ran["items"].as_array().unwrap();
    let check = |i: usize, duration: filmcraft_time::Tick| {
        let job = &items[i];
        assert_eq!(job["sourceItem"], subclips[i]);
        assert_eq!(job["status"], "done", "{job}");
        let out = Path::new(job["path"].as_str().unwrap());
        assert_ne!(out, Path::new(&input));
        let audio = filmcraft_media::open_path(out, &[]).unwrap();
        assert!((audio.info().duration - duration).seconds().abs() < 2.0 / 48_000.0, "{job}");
        audio.audio((samples_at(duration) / 2) as i64, 1, 48_000).unwrap().channels[0][0]
    };
    let quiet = check(0, cut);
    let loud = check(1, end - cut);
    assert!(quiet > 0.0 && loud > quiet * 2.0);
    assert_ne!(items[0]["path"], items[1]["path"]);
    assert_eq!(std::fs::read(input).unwrap(), original);
}

#[test]
fn a_bin_queues_nested_sequences_with_their_effects_and_reports_skipped_items() {
    let dir = Scratch(crate::media_test_util::tmp_dir("bin-images"));
    let previous = dir.path("Shot_000.png");
    std::fs::write(&previous, b"previous export").unwrap();
    let mut s = Session::default();
    let bin = s.execute("file.newBin", json!({"name": "Shots"})).unwrap()["bin"].as_u64().unwrap();
    let inner = s.execute("file.newBin", json!({"name": "Nested", "parent": bin})).unwrap()["bin"].as_u64().unwrap();
    let source =
        s.execute("file.newColorMatte", json!({"bin": bin, "name": "Shot", "color": "#ff0000", "width": 64, "height": 36, "seconds": 0.2})).unwrap()["item"]
            .as_u64()
            .unwrap();
    let script = s.execute("script.importText", json!({"bin": bin, "name": "Notes", "text": "Shot notes"})).unwrap()["item"].clone();
    let sequence = s.execute("file.newSequenceFromClip", json!({"items": [source]})).unwrap();
    let clip = sequence["clips"][0].as_u64().unwrap();
    let sequence = sequence["sequence"].as_u64().unwrap();
    s.execute("effects.setParam", json!({"clip": clip, "effect": "opacity", "param": "opacity", "value": 20.0})).unwrap();
    s.execute("markers.markIn", json!({"frame": 1})).unwrap();
    s.execute("markers.markOut", json!({"frame": 2})).unwrap();
    s.execute("project.moveToBin", json!({"bin": inner, "items": [sequence]})).unwrap();
    let batch = s.execute("export.queue.addBin", json!({"bin": bin, "path": dir.0, "format": "png", "start": true, "wait": true})).unwrap();
    assert_eq!(batch["skipped"][0]["item"], script);
    let items = batch["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    let edited = items.iter().find(|job| job["sequence"] == sequence).unwrap();
    let media = items.iter().find(|job| job["sourceItem"] == source).unwrap();
    let red = |job: &Value| {
        assert_eq!(job["status"], "done", "{job}");
        let image = image::open(job["result"]["path"].as_str().unwrap()).unwrap().to_rgb8();
        assert_eq!(image.dimensions(), (64, 36));
        image.get_pixel(32, 18)[0]
    };
    assert!(red(edited) < red(media));
    assert_eq!(edited["result"]["frames"], 2);
    assert_ne!(edited["result"]["path"], media["result"]["path"]);
    assert_eq!(std::fs::read(previous).unwrap(), b"previous export");
}

#[test]
fn bin_exports_reserve_the_audio_files_of_queued_mxf_outputs() {
    let dir = Scratch(crate::media_test_util::tmp_dir("bin-mxf"));
    let mut s = Session::default();
    let first = s.execute("file.newBin", json!({"name": "First"})).unwrap()["bin"].as_u64().unwrap();
    let second = s.execute("file.newBin", json!({"name": "Second"})).unwrap()["bin"].as_u64().unwrap();
    s.execute("file.newBarsAndTone", json!({"bin": first, "name": "Shot"})).unwrap();
    s.execute("file.newBarsAndTone", json!({"bin": second, "name": "Shot_A1"})).unwrap();
    let add = |s: &mut Session, bin| s.execute("export.queue.addBin", json!({"bin": bin, "path": dir.0, "format": "mxf-opatom"})).unwrap();
    let one = add(&mut s, first);
    let two = add(&mut s, second);
    let original = one["items"][0]["path"].as_str().unwrap();
    let later = two["items"][1]["path"].as_str().unwrap();
    assert!(!filmcraft_export::opatom_audio_paths(original, 2).iter().any(|audio| audio.eq_ignore_ascii_case(later)));
}

#[test]
fn aliased_bin_destinations_reserve_distinct_names_before_the_directory_exists() {
    let dir = Scratch(crate::media_test_util::tmp_dir("bin-paths"));
    let direct = dir.0.join("renders");
    #[cfg(unix)]
    let alias = {
        let parent = dir.0.join("parent");
        std::fs::create_dir(&parent).unwrap();
        let link = parent.join("link");
        std::os::unix::fs::symlink(&dir.0, &link).unwrap();
        link.join("new/../renders")
    };
    #[cfg(not(unix))]
    let alias = dir.0.join("new/../renders");
    let mut s = Session::default();
    let bin = s.execute("file.newBin", json!({"name": "Shots"})).unwrap()["bin"].clone();
    s.execute("file.newBarsAndTone", json!({"bin": bin, "name": "Shot", "width": 64, "height": 36})).unwrap();
    s.execute("export.queue.addBin", json!({"bin": bin, "path": direct, "format": "wav"})).unwrap();
    let queued = s.execute("export.queue.addBin", json!({"bin": bin, "path": alias, "format": "wav"})).unwrap();
    let a = Path::new(queued["items"][0]["path"].as_str().unwrap());
    let b = Path::new(queued["items"][1]["path"].as_str().unwrap());
    assert_ne!(a.file_name(), b.file_name());
    // the output keeps the folder as given, not its resolved form
    assert!(b.starts_with(std::path::absolute(&alias).unwrap()), "{}", b.display());
    assert!(!direct.exists());
}

#[test]
fn a_bin_destination_through_a_missing_folder_sees_the_files_of_the_folder_it_resolves_to() {
    let dir = Scratch(crate::media_test_util::tmp_dir("bin-alias-existing"));
    let renders = dir.0.join("renders");
    std::fs::create_dir(&renders).unwrap();
    std::fs::write(renders.join("Shot.wav"), b"earlier export").unwrap();
    // `new` does not exist, so this folder cannot be listed as written; the export creates it
    let alias = dir.0.join("new/../renders");
    let mut s = Session::default();
    let bin = s.execute("file.newBin", json!({"name": "Shots"})).unwrap()["bin"].clone();
    s.execute("file.newBarsAndTone", json!({"bin": bin, "name": "Shot", "width": 64, "height": 36})).unwrap();
    let queued = s.execute("export.queue.addBin", json!({"bin": bin, "path": alias, "format": "wav"})).unwrap();
    let path = Path::new(queued["items"][0]["path"].as_str().unwrap());
    assert_eq!(path.file_name().unwrap(), "Shot_2.wav", "{}", path.display());
    assert!(path.starts_with(std::path::absolute(&alias).unwrap()), "the output keeps the absolute folder as given: {}", path.display());
    assert_eq!(std::fs::read(renders.join("Shot.wav")).unwrap(), b"earlier export");
}

#[test]
#[cfg(unix)]
fn bin_destination_lists_existing_outputs_at_the_exact_virtual_path() {
    struct Virtual;
    impl crate::Services for Virtual {
        fn read_file(&self, _path: &str) -> std::io::Result<Vec<u8>> {
            Err(std::io::ErrorKind::NotFound.into())
        }
        fn write_file(&self, _path: &str, _data: &[u8]) -> std::io::Result<()> {
            Ok(())
        }
        fn exclusive_writes(&self, _dir: &str) -> bool {
            true
        }
        fn export_in_memory(&self) -> bool {
            true
        }
        fn list_dir(&self, dir: &str) -> Option<std::io::Result<Vec<String>>> {
            Some(Ok(if dir == "/exports/new/../renders" { vec!["Shot.wav".into()] } else { Vec::new() }))
        }
    }
    let mut s = Session::new(std::sync::Arc::new(Virtual));
    let bin = s.execute("file.newBin", json!({"name": "Shots"})).unwrap()["bin"].clone();
    s.execute("file.newBarsAndTone", json!({"bin": bin, "name": "Shot", "width": 64, "height": 36})).unwrap();
    let queued = s.execute("export.queue.addBin", json!({"bin": bin, "path": "/exports/new/../renders", "format": "wav"})).unwrap();
    assert_eq!(queued["items"][0]["path"], "/exports/new/../renders/Shot_2.wav");
}

#[test]
fn a_job_that_does_not_start_discards_only_the_exclusive_caption_sidecar_it_wrote() {
    use std::collections::BTreeSet;
    use std::sync::{Arc, Mutex};
    #[derive(Default)]
    struct Files(Mutex<BTreeSet<String>>);
    impl crate::Services for Files {
        fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
            Err(std::io::Error::new(std::io::ErrorKind::NotFound, path.to_string()))
        }
        fn write_file(&self, path: &str, _data: &[u8]) -> std::io::Result<()> {
            self.0.lock().unwrap().insert(path.to_string());
            Ok(())
        }
        fn remove_file(&self, path: &str) -> std::io::Result<()> {
            self.0.lock().unwrap().remove(path).then_some(()).ok_or_else(|| std::io::ErrorKind::NotFound.into())
        }
    }
    let files = Arc::new(Files::default());
    let s = Session::new(files.clone());
    for path in ["bin.srt", "single.srt"] {
        crate::Services::write_file(&*files, path, b"caption").unwrap();
    }
    crate::export_tools::discard_sidecar(&s, false, Some("single.srt"));
    crate::export_tools::discard_sidecar(&s, true, None);
    assert_eq!(files.0.lock().unwrap().len(), 2, "an ordinary export's sidecar is not this job's to remove");
    crate::export_tools::discard_sidecar(&s, true, Some("bin.srt"));
    assert_eq!(files.0.lock().unwrap().iter().collect::<Vec<_>>(), ["single.srt"]);
}

#[test]
fn ordinary_queue_add_refuses_a_bin_jobs_reserved_movie_stills_or_sidecars() {
    let dir = Scratch(crate::media_test_util::tmp_dir("bin-queue-reservations"));
    let destination = dir.0.join("renders");
    let alias = dir.0.join("new/../renders");
    let mut s = Session::default();
    let clip = s.execute("file.newBarsAndTone", json!({"name": "Shot", "width": 64, "height": 36, "seconds": 0.25})).unwrap()["item"].clone();
    let sequence = s.execute("file.newSequenceFromClip", json!({"items": [clip]})).unwrap()["sequence"].clone();
    s.execute("captions.add", json!({"seconds": 0, "durationSeconds": 0.125, "text": "Shot caption"})).unwrap();
    let bin = s.execute("file.newBinFromSelection", json!({"items": [sequence], "name": "Shots"})).unwrap()["bin"].clone();
    let add_bin = |s: &mut Session, format: &str| {
        s.execute("export.queue.addBin", json!({"bin": bin, "path": destination, "format": format, "captionSidecar": "srt"})).unwrap()["items"][0]["path"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let conflict = |s: &mut Session, params: Value| {
        let error = s.execute("export.queue.add", params).unwrap_err();
        assert!(error.to_string().contains("overlaps output reserved by bin export"), "{error}");
        assert_eq!(queue(s).len(), 1);
    };

    let movie = add_bin(&mut s, "prores");
    let movie = alias.join(Path::new(&movie).file_name().unwrap());
    conflict(&mut s, json!({"path": movie, "format": "prores"}));
    let audio = movie.with_extension("wav");
    conflict(&mut s, json!({"path": audio, "format": "wav", "captionSidecar": "srt"}));
    s.execute("export.queue.add", json!({"path": audio, "format": "wav"})).unwrap();
    s.execute("export.queue.clear", json!({"all": true})).unwrap();

    let stills = add_bin(&mut s, "png");
    conflict(&mut s, json!({"path": stills, "format": "png"}));
    s.execute("export.queue.clear", json!({"all": true})).unwrap();

    let atom = add_bin(&mut s, "mxf-opatom");
    let companion = &filmcraft_export::opatom_audio_paths(&atom, 2)[0];
    conflict(&mut s, json!({"path": companion, "format": "mxf-op1a"}));
}

#[test]
fn a_version_number_does_not_land_on_a_bin_jobs_reserved_sidecar() {
    let dir = Scratch(crate::media_test_util::tmp_dir("bin-queue-version"));
    let destination = dir.0.join("renders");
    let mut s = Session::default();
    let clip = s.execute("file.newBarsAndTone", json!({"name": "Shot_r2", "width": 64, "height": 36, "seconds": 0.25})).unwrap()["item"].clone();
    let sequence = s.execute("file.newSequenceFromClip", json!({"items": [clip]})).unwrap()["sequence"].clone();
    s.execute("captions.add", json!({"seconds": 0, "durationSeconds": 0.125, "text": "Shot caption"})).unwrap();
    let bin = s.execute("file.newBinFromSelection", json!({"items": [sequence], "name": "Shots"})).unwrap()["bin"].clone();
    let added = s.execute("export.queue.addBin", json!({"bin": bin, "path": destination, "format": "prores", "captionSidecar": "srt"})).unwrap();
    let movie = PathBuf::from(added["items"][0]["path"].as_str().unwrap());
    let plain = movie.with_file_name(movie.file_name().unwrap().to_string_lossy().replace("_r2", "")).with_extension("wav");
    assert_ne!(plain.file_stem(), movie.file_stem(), "the bin's file carries the version ending");

    // the plain name is free; with its version ending, its caption file is the bin's
    let error = s.execute("export.queue.add", json!({"path": plain, "format": "wav", "captionSidecar": "srt", "versionNumber": 2})).unwrap_err();
    assert!(error.to_string().contains("another queued export writes Shot_r2.srt"), "{error}");
    assert_eq!(queue(&mut s).len(), 1);
    s.execute("export.queue.add", json!({"path": plain, "format": "wav", "captionSidecar": "srt", "versionNumber": 3})).unwrap();
    assert_eq!(queue(&mut s).len(), 2);
}

#[test]
fn bin_exports_keep_files_created_after_enqueue_and_retry_to_a_free_name() {
    let dir = Scratch(crate::media_test_util::tmp_dir("bin-no-clobber"));
    let mut s = Session::default();
    let bin = s.execute("file.newBin", json!({"name": "Shots"})).unwrap()["bin"].clone();
    s.execute("file.newBarsAndTone", json!({"bin": bin, "name": "Shot", "width": 64, "height": 36, "seconds": 0.125})).unwrap();
    for format in ["wav", "png"] {
        let folder = dir.0.join(format);
        std::fs::create_dir(&folder).unwrap();
        let added = s.execute("export.queue.addBin", json!({"bin": bin, "path": folder, "format": format})).unwrap();
        let id = added["added"][0].clone();
        let base = added["items"][0]["path"].as_str().unwrap();
        let path = if format == "png" { filmcraft_export::image_sequence_path(base, 0, 3) } else { base.to_string() };
        std::fs::write(&path, b"another writer").unwrap();

        let failed = s.execute("export.queue.start", json!({"wait": true})).unwrap();
        assert_eq!(failed["items"][0]["status"], "failed", "{failed}");
        assert_eq!(std::fs::read(&path).unwrap(), b"another writer");
        let retried = s.execute("export.queue.retry", json!({"id": id, "start": true, "wait": true})).unwrap();
        let job = &retried["items"][0];
        assert_eq!(job["status"], "done", "{job}");
        assert_ne!(job["path"], base);
        assert_eq!(std::fs::read(&path).unwrap(), b"another writer");
        s.execute("export.queue.clear", json!({})).unwrap();
    }
}

#[test]
fn a_bin_job_keeps_a_foreign_caption_sidecar_and_removes_its_own_when_it_fails() {
    let dir = Scratch(crate::media_test_util::tmp_dir("bin-sidecar"));
    let mut s = Session::default();
    let clip = s.execute("file.newBarsAndTone", json!({"name": "Shot", "width": 64, "height": 36, "seconds": 0.25})).unwrap()["item"].clone();
    let sequence = s.execute("file.newSequenceFromClip", json!({"items": [clip]})).unwrap()["sequence"].clone();
    s.execute("captions.add", json!({"seconds": 0, "durationSeconds": 0.125, "text": "Caption from the shot"})).unwrap();
    let bin = s.execute("file.newBinFromSelection", json!({"items": [sequence], "name": "Shots"})).unwrap()["bin"].clone();
    let added = s.execute("export.queue.addBin", json!({"bin": bin, "path": dir.0, "format": "wav", "captionSidecar": "srt"})).unwrap();
    let sidecar = Path::new(added["items"][0]["path"].as_str().unwrap()).with_extension("srt");
    std::fs::write(&sidecar, b"already here").unwrap();
    let failed = s.execute("export.queue.start", json!({"wait": true})).unwrap();
    assert_eq!(failed["items"][0]["status"], "failed", "{failed}");
    assert_eq!(std::fs::read(sidecar).unwrap(), b"already here");

    // the job writes its sidecar, then finds its media name taken: the sidecar goes with it
    s.execute("export.queue.clear", json!({"all": true})).unwrap();
    let added = s.execute("export.queue.addBin", json!({"bin": bin, "path": dir.0, "format": "wav", "captionSidecar": "srt"})).unwrap();
    let media = added["items"][0]["path"].as_str().unwrap();
    std::fs::write(media, b"another writer").unwrap();
    let failed = s.execute("export.queue.start", json!({"wait": true})).unwrap();
    assert_eq!(failed["items"][0]["status"], "failed", "{failed}");
    assert!(!Path::new(media).with_extension("srt").exists());
}

#[test]
fn bin_names_avoid_only_existing_files_they_would_meet() {
    let dir = Scratch(crate::media_test_util::tmp_dir("bin-numbered"));
    std::fs::write(dir.0.join("Take2.mov"), b"other").unwrap();
    let mut s = Session::default();
    let bin = s.execute("file.newBin", json!({"name": "Shots"})).unwrap()["bin"].clone();
    s.execute("file.newBarsAndTone", json!({"bin": bin, "name": "Take", "width": 64, "height": 36, "seconds": 0.125})).unwrap();
    let added = s.execute("export.queue.addBin", json!({"bin": bin, "path": dir.0, "format": "wav"})).unwrap();
    assert_eq!(Path::new(added["items"][0]["path"].as_str().unwrap()).file_name().unwrap(), "Take.wav");
}

#[test]
fn bin_add_refuses_a_folder_without_exclusive_file_creation() {
    struct Plain;
    impl crate::Services for Plain {
        fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
            Err(std::io::Error::new(std::io::ErrorKind::NotFound, path.to_string()))
        }
        fn write_file(&self, _path: &str, _data: &[u8]) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut s = Session::new(std::sync::Arc::new(Plain));
    let bin = s.execute("file.newBin", json!({"name": "Shots"})).unwrap()["bin"].clone();
    s.execute("file.newColorMatte", json!({"bin": bin, "width": 64, "height": 36, "seconds": 0.125})).unwrap();
    let error = s.execute("export.queue.addBin", json!({"bin": bin, "path": "/opfs/renders", "format": "png"})).unwrap_err();
    assert!(error.to_string().contains("exclusively"), "{error}");
    assert!(queue(&mut s).is_empty());
}

#[test]
fn a_bin_skips_incompatible_streams_and_bad_ranges_but_queues_valid_siblings() {
    let dir = Scratch(crate::media_test_util::tmp_dir("bin-skips"));
    let mut s = Session::default();
    let bin = s.execute("file.newBin", json!({"name": "Sources"})).unwrap()["bin"].clone();
    let picture = s.execute("file.newColorMatte", json!({"bin": bin, "width": 64, "height": 36, "seconds": 0.25})).unwrap()["item"].clone();
    let audio_path = dir.path("tone.wav");
    let wav = filmcraft_export::write_wav(&[0.125; 12_000], 1, 48_000, filmcraft_export::SampleFormat::Int16).unwrap();
    std::fs::write(&audio_path, wav).unwrap();
    let audio = s.execute("file.import", json!({"paths": [audio_path], "bin": bin})).unwrap()["items"][0].clone();
    let bad = s.execute("file.newBarsAndTone", json!({"bin": bin, "width": 64, "height": 36, "seconds": 0.25})).unwrap()["item"].clone();
    s.execute("project.setMarks", json!({"item": bad, "in": filmcraft_time::Tick::from_seconds_f64(1.0).0})).unwrap();
    for (format, source, wrong) in [("png", picture.clone(), audio.clone()), ("wav", audio, picture)] {
        let queued = s.execute("export.queue.addBin", json!({"bin": bin, "path": dir.0, "format": format})).unwrap();
        assert_eq!(queued["items"].as_array().unwrap().len(), 1);
        assert_eq!(queued["items"][0]["sourceItem"], source);
        let skipped = queued["skipped"].as_array().unwrap();
        assert!(skipped.iter().any(|entry| entry["item"] == wrong && entry["reason"].as_str().unwrap().contains("requires")));
        assert!(skipped.iter().any(|entry| entry["item"] == bad && entry["reason"].as_str().unwrap().contains("positive duration")));
        s.execute("export.queue.clear", json!({"all": true})).unwrap();
    }
}

#[test]
fn bin_exports_keep_surround_channels_separate_with_a_surround_preset() {
    let dir = Scratch(crate::media_test_util::tmp_dir("bin-surround"));
    let source = dir.path("surround.wav");
    let frame = [0.0625, 0.125, 0.1875, 0.25, 0.3125, 0.375];
    let wav = filmcraft_export::write_wav(&frame.repeat(12_000), 6, 48_000, filmcraft_export::SampleFormat::Int16).unwrap();
    std::fs::write(&source, wav).unwrap();
    let mut s = Session::default();
    let bin = s.execute("file.newBin", json!({"name": "Surround"})).unwrap()["bin"].clone();
    s.execute("file.import", json!({"paths": [source], "bin": bin})).unwrap();
    let result = s
        .execute(
            "export.queue.addBin",
            json!({"bin": bin, "path": dir.0, "format": "wav", "settings": {"audio": {"channels": 6}}, "start": true, "wait": true}),
        )
        .unwrap();
    let job = &result["items"][0];
    assert_eq!(job["status"], "done", "{job}");
    let audio = filmcraft_media::open_path(Path::new(job["path"].as_str().unwrap()), &[]).unwrap().audio(6_000, 1, 48_000).unwrap();
    let levels: Vec<_> = audio.channels.iter().map(|ch| ch[0]).collect();
    assert_eq!(levels.len(), frame.len());
    assert!(levels.iter().zip(frame).all(|(got, wanted)| (got - wanted).abs() < 0.001), "{levels:?}");
}

#[test]
fn bin_add_rejects_bad_ids_and_bins_without_renderable_items() {
    let dir = Scratch(crate::media_test_util::tmp_dir("bin-empty"));
    let mut s = Session::default();
    let bin = s.execute("file.newBin", json!({"name": "Empty"})).unwrap()["bin"].as_u64().unwrap();
    for (params, error) in [
        (json!({}), "need a Project bin id"),
        (json!({"bin": [bin]}), "need a Project bin id"),
        (json!({"bin": -1}), "need a Project bin id"),
        (json!({"bin": bin as f64 + 0.25}), "need a Project bin id"),
        (json!({"bin": u64::MAX}), "no Project bin"),
        (json!({"bin": bin}), "is empty"),
    ] {
        let actual = s.execute("export.queue.addBin", params.clone()).unwrap_err().to_string();
        assert!(actual.contains(error), "{params}: {actual}");
    }
    s.execute("script.create", json!({"bin": bin, "name": "Notes"})).unwrap();
    let error = s.execute("export.queue.addBin", json!({"bin": bin, "path": dir.0})).unwrap_err();
    assert!(error.to_string().contains("contains no exportable clips or sequences"), "{error}");
    s.execute("file.newBarsAndTone", json!({"bin": bin, "width": 64, "height": 36, "seconds": 0.125})).unwrap();
    // a range key is refused whatever its value: a mistyped or unparseable one is not "absent"
    for range in [
        json!({"range": "entire"}),
        json!({"ranges": ["entire"]}),
        json!({"startSeconds": 0, "endSeconds": 0.1}),
        json!({"startFrame": "10"}),
        json!({"endFrame": 2.5}),
        json!({"startTimecode": "bad"}),
        json!({"endTimecode": 7}),
        json!({"endTime": "soon"}),
    ] {
        let mut params = json!({"bin": bin, "path": dir.0, "format": "wav"});
        params.as_object_mut().unwrap().extend(range.as_object().unwrap().clone());
        let error = s.execute("export.queue.addBin", params).unwrap_err();
        assert!(error.to_string().contains("each item exports its own range"), "{range}: {error}");
    }
    assert!(queue(&mut s).is_empty());
}

#[test]
fn queue_orders_cancels_and_retries() {
    let mut s = demo();
    let dir = Scratch::new("queue");
    let add = |s: &mut Session, name: &str, preset: &str| -> u64 {
        let r =
            s.execute("export.queue.add", json!({"preset": preset, "path": dir.path(name), "range": "custom", "startSeconds": 0, "endSeconds": 0.25})).unwrap();
        r["added"][0].as_u64().unwrap()
    };
    let a = add(&mut s, "a.mp4", "Match Source – Adaptive Low Bitrate");
    let b = add(&mut s, "b.mov", "Apple ProRes 422 Proxy");
    let c = add(&mut s, "c.wav", "Waveform Audio 48 kHz 16-bit");
    let d = add(&mut s, "d.mp4", "Match Source – Adaptive Low Bitrate");
    assert!(queue(&mut s).iter().all(|i| i["status"] == "ready"));
    // reorder: c to the front, a one down
    s.execute("export.queue.move", json!({"id": c, "to": 0})).unwrap();
    s.execute("export.queue.move", json!({"id": a, "by": 1})).unwrap();
    let order: Vec<u64> = queue(&mut s).iter().map(|i| i["id"].as_u64().unwrap()).collect();
    assert_eq!(order, [c, b, a, d]);
    // cancel one before it starts, then run the queue to completion
    s.execute("export.queue.cancel", json!({"id": d})).unwrap();
    s.execute("export.queue.start", json!({"wait": true})).unwrap();
    let items = queue(&mut s);
    let status = |id: u64| items.iter().find(|i| i["id"] == id).unwrap()["status"].clone();
    assert_eq!([status(c), status(b), status(a), status(d)], [json!("done"), json!("done"), json!("done"), json!("cancelled")]);
    // jobs ran in queue order
    let job = |id: u64| items.iter().find(|i| i["id"] == id).unwrap()["job"].as_u64().unwrap();
    assert!(job(c) < job(b) && job(b) < job(a));
    for f in ["a.mp4", "b.mov", "c.wav"] {
        assert!(Path::new(&dir.path(f)).exists(), "{f}");
    }
    assert!(!Path::new(&dir.path("d.mp4")).exists());
    // retry the cancelled one
    s.execute("export.queue.retry", json!({"id": d, "start": true, "wait": true})).unwrap();
    assert_eq!(queue(&mut s).iter().find(|i| i["id"] == d).unwrap()["status"], "done");
    assert!(Path::new(&dir.path("d.mp4")).exists());
    assert!(s.execute("export.queue.retry", json!({"id": 999})).is_err());
    // clear finished
    s.execute("export.queue.clear", json!({})).unwrap();
    assert!(queue(&mut s).is_empty());
}

#[test]
fn queue_move_by_extreme_offsets_clamps_instead_of_overflowing() {
    let mut s = demo();
    let ids: Vec<u64> = (0..3)
        .map(|_| {
            let r = s.execute("export.queue.add", json!({"preset": "Waveform Audio 48 kHz 16-bit", "path": "queued-output/"})).unwrap();
            r["added"][0].as_u64().unwrap()
        })
        .collect();
    let order = |s: &mut Session| -> Vec<u64> { queue(s).iter().map(|i| i["id"].as_u64().unwrap()).collect() };
    s.execute("export.queue.move", json!({"id": ids[1], "by": i64::MAX})).unwrap();
    assert_eq!(order(&mut s), [ids[0], ids[2], ids[1]]);
    s.execute("export.queue.move", json!({"id": ids[1], "by": i64::MIN})).unwrap();
    assert_eq!(order(&mut s), [ids[1], ids[0], ids[2]]);
}

#[test]
fn queue_cancels_a_running_export_and_retries_a_failed_one() {
    let mut s = demo();
    let dir = Scratch::new("queue-cancel");
    // a long encode, cancelled while it runs
    let long = s.execute("export.queue.add", json!({"preset": "Apple ProRes 422 HQ", "path": dir.path("long.mov"), "range": "entire", "start": true})).unwrap()
        ["added"][0]
        .as_u64()
        .unwrap();
    assert_eq!(queue(&mut s)[0]["status"], "encoding");
    s.execute("export.queue.cancel", json!({"id": long, "wait": true})).unwrap();
    assert_eq!(queue(&mut s)[0]["status"], "cancelled");
    // a failure (the output directory cannot be created: a file is in the way) and a retry
    std::fs::write(dir.path("blocker"), b"x").unwrap();
    let bad = s
        .execute(
            "export.queue.add",
            json!({"preset": "Waveform Audio 48 kHz 16-bit", "path": dir.path("blocker/x.wav"), "range": "custom", "startSeconds": 0, "endSeconds": 0.1}),
        )
        .unwrap()["added"][0]
        .as_u64()
        .unwrap();
    s.execute("export.queue.start", json!({"wait": true})).unwrap();
    let it = queue(&mut s).into_iter().find(|i| i["id"] == bad).unwrap();
    assert_eq!(it["status"], "failed");
    assert!(it["error"].as_str().unwrap().contains("I/O"), "{it}");
    s.execute("export.queue.retry", json!({"id": bad})).unwrap();
    assert_eq!(queue(&mut s).into_iter().find(|i| i["id"] == bad).unwrap()["status"], "ready");
    s.execute("export.queue.remove", json!({"id": bad})).unwrap();
    assert!(queue(&mut s).iter().all(|i| i["id"] != bad));
}

#[test]
fn jobs_and_queue_items_report_the_time_they_have_left() {
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use crate::export_tools::QueueStatus;
    let mut s = demo();
    let dir = Scratch::new("eta");
    let job = crate::Job::new(77, "Exporting".into(), crate::JobKind::Queue);
    job.progress.total.store(1000, Ordering::Relaxed);
    assert!(job.to_json()["etaSeconds"].is_null(), "no speed measured yet");
    // 50 units a second for 5 s, read from the near future (the JSON reads the real clock, which is then behind them)
    let t0 = web_time::Instant::now() + Duration::from_secs(60);
    for i in 0..=50u64 {
        job.progress.done.store(i * 5, Ordering::Relaxed);
        job.progress.eta_at(t0 + Duration::from_millis(i * 100));
    }
    let eta = job.to_json()["etaSeconds"].as_f64().expect("a number once the job has a speed");
    assert!((eta - 15.0).abs() < 0.5, "750 units left at 50 a second: {eta}");
    s.jobs.push(job);

    // a queue item encoding that job shows it; one that waits shows nothing
    for name in ["a.wav", "b.wav"] {
        s.execute(
            "export.queue.add",
            json!({"preset": "Waveform Audio 48 kHz 16-bit", "path": dir.path(name), "range": "custom", "startSeconds": 0, "endSeconds": 0.25}),
        )
        .unwrap();
    }
    s.export_queue.items[0].status = QueueStatus::Encoding;
    s.export_queue.items[0].job = Some(77);
    let items = queue(&mut s);
    assert!((items[0]["etaSeconds"].as_f64().expect("encoding") - 15.0).abs() < 0.5, "{}", items[0]);
    assert_eq!(items[0]["status"], "encoding");
    assert!(items[1]["etaSeconds"].is_null(), "{}", items[1]);
    // and `jobs.list` carries it too
    let jobs = s.execute("jobs.list", json!({})).unwrap();
    let listed = jobs["jobs"].as_array().or(jobs.as_array()).expect("a list of jobs").iter().find(|j| j["id"] == 77).cloned().expect("the job is listed");
    assert!(listed["etaSeconds"].as_f64().is_some(), "{listed}");
}

#[test]
fn a_waiting_queue_start_sees_a_running_encode_through_then_the_rest() {
    // an item started without waiting is still encoding when `export.queue.start` waits: the call
    // returns once that encode is done and the rest of the queue is exported (#4143)
    use crate::export_tools::QueueStatus;
    let mut s = demo();
    let dir = Scratch::new("queue-wait");
    for name in ["running.wav", "next.wav"] {
        s.execute(
            "export.queue.add",
            json!({"preset": "Waveform Audio 48 kHz 16-bit", "path": dir.path(name), "range": "custom", "startSeconds": 0, "endSeconds": 0.25}),
        )
        .unwrap();
    }
    // the first item's encode runs in the background and ends a little later
    let job = crate::Job::new(77, "Exporting".into(), crate::JobKind::Queue);
    let (result, progress) = (job.result.clone(), job.progress.clone());
    s.jobs.push(job);
    s.export_queue.items[0].status = QueueStatus::Encoding;
    s.export_queue.items[0].job = Some(77);
    s.export_queue.running = true;
    let ender = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(300));
        let report = filmcraft_export::Report { frames: 1, ..Default::default() };
        *result.lock().unwrap() = Some(Ok(report));
        progress.finished.store(true, std::sync::atomic::Ordering::Relaxed);
    });
    s.execute("export.queue.start", json!({"wait": true})).unwrap();
    let items = queue(&mut s);
    assert_eq!(items[0]["status"], "done", "{}", items[0]);
    assert_eq!(items[1]["status"], "done", "the rest of the queue ran: {}", items[1]);
    assert!(std::fs::metadata(dir.path("next.wav")).map(|m| m.len() > 44).unwrap_or(false));
    ender.join().unwrap();
}

#[test]
fn a_waiting_cancel_of_one_item_does_not_wait_for_another_items_encode() {
    // B is cancelled before it starts while A still encodes: the cancel returns at once (#4143)
    use crate::export_tools::QueueStatus;
    let mut s = demo();
    let dir = Scratch::new("queue-cancel-one");
    for name in ["a.wav", "b.wav"] {
        s.execute(
            "export.queue.add",
            json!({"preset": "Waveform Audio 48 kHz 16-bit", "path": dir.path(name), "range": "custom", "startSeconds": 0, "endSeconds": 0.25}),
        )
        .unwrap();
    }
    // A's encode runs in the background and ends well after the cancel
    let job = crate::Job::new(78, "Exporting".into(), crate::JobKind::Queue);
    let (result, progress) = (job.result.clone(), job.progress.clone());
    s.jobs.push(job);
    s.export_queue.items[0].status = QueueStatus::Encoding;
    s.export_queue.items[0].job = Some(78);
    s.export_queue.running = true;
    let ender = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(2));
        *result.lock().unwrap() = Some(Ok(filmcraft_export::Report { frames: 1, ..Default::default() }));
        progress.finished.store(true, std::sync::atomic::Ordering::Relaxed);
    });
    let b = s.export_queue.items[1].id;
    let r = s.execute("export.queue.cancel", json!({"id": b, "wait": true})).unwrap();
    let items = r["items"].as_array().unwrap();
    assert_eq!(items[1]["status"], "cancelled", "{}", items[1]);
    assert_eq!(items[0]["status"], "encoding", "the cancel of B waited for A: {}", items[0]);
    ender.join().unwrap();
}

#[test]
fn a_waiting_queue_never_returns_with_an_encode_unsettled() {
    // an encode that ends between the queue's look at it and its decision to wait is still settled
    // before `pump_queue` returns (#4143). 3000 finished encodes after it make that gap a few
    // milliseconds wide, and the encode ends at points spread across it.
    use crate::export_tools::{QueueItem, QueueStatus, pump_queue};
    let mut s = demo();
    let dir = Scratch::new("queue-settle");
    s.execute(
        "export.queue.add",
        json!({"preset": "Waveform Audio 48 kHz 16-bit", "path": dir.path("x.wav"), "range": "custom", "startSeconds": 0, "endSeconds": 0.25}),
    )
    .unwrap();
    let base = s.export_queue.items[0].clone();
    let finished = || Some(Ok(filmcraft_export::Report { frames: 1, ..Default::default() }));
    for delay_us in (0..40u64).map(|k| k * 100) {
        s.jobs.clear();
        s.export_queue.items.clear();
        for k in 0..3001u64 {
            let job = crate::Job::new(1000 + k, String::new(), crate::JobKind::Queue);
            if k > 0 {
                *job.result.lock().unwrap() = finished();
            }
            s.jobs.push(job);
            s.export_queue.items.push(QueueItem { id: k + 1, status: QueueStatus::Encoding, job: Some(1000 + k), ..base.clone() });
        }
        s.export_queue.running = true;
        let result = s.jobs[0].result.clone();
        let ender = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_micros(delay_us));
            *result.lock().unwrap() = finished();
        });
        pump_queue(&mut s, true);
        ender.join().unwrap();
        assert_eq!(s.export_queue.items[0].status, QueueStatus::Done, "ended after {delay_us} µs: returned with the encode unsettled");
    }
}

#[test]
fn hardware_encoding_is_off_unless_asked_for() {
    use filmcraft_export::HardwareEncoding::{Auto, Off};
    let s = demo();
    let setting = |p: Value| crate::export_tools::settings_from_params(&s, &p, "file.exportMedia").map(|(_, st)| st.hardware_encoding);
    assert_eq!(setting(json!({"path": "x.mp4"})).unwrap(), Off);
    assert_eq!(setting(json!({"path": "x.mp4", "hardwareEncoding": "auto"})).unwrap(), Auto);
    assert_eq!(setting(json!({"path": "x.mp4", "hardwareEncoding": "off"})).unwrap(), Off);
    // a boolean is understood too: true is auto
    assert_eq!(setting(json!({"path": "x.mp4", "hardwareEncoding": true})).unwrap(), Auto);
    assert_eq!(setting(json!({"path": "x.mp4", "hardwareEncoding": false})).unwrap(), Off);
    // anything else names the choices
    let e = setting(json!({"path": "x.mp4", "hardwareEncoding": "gpu"})).unwrap_err().to_string();
    assert!(e.contains("off | auto"), "{e}");
    // and it travels in the settings object, with the default filling in when it is missing
    assert_eq!(setting(json!({"path": "x.mp4", "settings": {"hardwareEncoding": "auto"}})).unwrap(), Auto);
    let old: filmcraft_export::ExportSettings = serde_json::from_value(json!({"format": "h264"})).unwrap();
    assert_eq!(old.hardware_encoding, Off);
}

/// A `bitrateKbps` in `settings` is the bitrate, as the flat `bitrateKbps` is, also over a preset
/// whose bitrate adapts to the frame size (every Match Source preset).
#[test]
fn settings_bitrate_replaces_a_presets_adaptive_bitrate() {
    use filmcraft_export::ExportSettings;
    use filmcraft_export::presets::DEFAULT_PRESET;
    use filmcraft_time::FrameRate;
    let s = demo();
    let settings = |p: &Value| crate::export_tools::settings_from_params(&s, p, "file.exportMedia").map(|(_, st)| st).unwrap();
    let target = |st: &ExportSettings| st.resolve(720, 480, FrameRate::FPS_29_97, 48_000).target_kbps;
    // the preset alone: 720 x 480 x 29.97 fps x 0.2 bits per pixel
    assert_eq!(target(&settings(&json!({"path": "x.mp4", "preset": DEFAULT_PRESET}))), 2072);
    for p in [
        json!({"path": "x.mp4", "preset": DEFAULT_PRESET, "settings": {"bitrateKbps": 5000}}),
        json!({"path": "x.mp4", "preset": DEFAULT_PRESET, "bitrateKbps": 5000}),
        json!({"path": "x.mp4", "settings": {"bitrateKbps": 5000}}),
        json!({"path": "x.mp4", "bitrateKbps": 5000}),
    ] {
        let st = settings(&p);
        assert_eq!(st.adaptive_bitrate, None, "{p}");
        assert_eq!(target(&st), 5000, "{p}");
    }
    // an adaptive bitrate given with it still wins
    let p = json!({"path": "x.mp4", "preset": DEFAULT_PRESET, "settings": {"bitrateKbps": 5000, "adaptiveBitrate": 0.1}});
    assert_eq!(target(&settings(&p)), 1036);
}

#[test]
fn crf_param_picks_constant_quality() {
    use filmcraft_export::BitrateMode::{Cbr, Crf, Vbr1Pass};
    let s = demo();
    let setting = |p: Value| crate::export_tools::settings_from_params(&s, &p, "file.exportMedia").map(|(_, st)| (st.bitrate_mode, st.crf));
    assert_eq!(setting(json!({"path": "x.mp4"})).unwrap(), (Vbr1Pass, 23.0));
    // a factor alone means CRF mode; the mode can also be named, or another one kept explicitly
    assert_eq!(setting(json!({"path": "x.mp4", "crf": 18})).unwrap(), (Crf, 18.0));
    assert_eq!(setting(json!({"path": "x.mp4", "bitrateMode": "crf"})).unwrap(), (Crf, 23.0));
    assert_eq!(setting(json!({"path": "x.mp4", "bitrateMode": "cbr", "crf": 18})).unwrap(), (Cbr, 18.0));
    let e = setting(json!({"path": "x.mp4", "bitrateMode": "abr"})).unwrap_err().to_string();
    assert!(e.contains("crf"), "{e}");
}

#[test]
fn exr_compression_param_is_parsed_and_defaults_to_none() {
    use filmcraft_export::ExrCompression::{None as Plain, Rle, Zip, Zips};
    let s = demo();
    let setting = |p: Value| crate::export_tools::settings_from_params(&s, &p, "file.exportMedia").map(|(_, st)| st.exr_compression);
    assert_eq!(setting(json!({"path": "x.exr", "format": "exr"})).unwrap(), Plain);
    for (name, want) in [("none", Plain), ("rle", Rle), ("zips", Zips), ("zip", Zip)] {
        assert_eq!(setting(json!({"path": "x.exr", "format": "exr", "exrCompression": name})).unwrap(), want);
    }
    let e = setting(json!({"path": "x.exr", "format": "exr", "exrCompression": "piz"})).unwrap_err().to_string();
    assert!(e.contains("none | rle | zips | zip"), "{e}");
    let old: filmcraft_export::ExportSettings = serde_json::from_value(json!({"format": "exr"})).unwrap();
    assert_eq!(old.exr_compression, Plain);
}

#[test]
fn queue_exports_several_sequences_and_ranges() {
    let mut s = demo();
    let dir = Scratch::new("queue-many");
    let first = s.state.active_sequence.unwrap();
    let second = s.execute("file.newSequence", json!({"name": "Second Cut", "width": 640, "height": 360, "fps": 25})).unwrap()["sequence"].as_u64().unwrap();
    let r = s
        .execute(
            "export.queue.add",
            json!({"preset": "Waveform Audio 48 kHz 16-bit", "path": format!("{}/", dir.0.display()), "sequences": [first.0, second], "range": "custom", "startSeconds": 0, "endSeconds": 0.5}),
        )
        .unwrap();
    assert_eq!(r["added"].as_array().unwrap().len(), 2);
    let r = s
        .execute(
            "export.queue.add",
            json!({"preset": "Waveform Audio 48 kHz 16-bit", "sequence": first.0, "path": dir.path("parts.wav"),
                   "ranges": [{"startSeconds": 0, "endSeconds": 0.5}, {"startSeconds": 1, "endSeconds": 1.25}]}),
        )
        .unwrap();
    assert_eq!(r["added"].as_array().unwrap().len(), 2);
    s.execute("export.queue.start", json!({"wait": true})).unwrap();
    assert!(queue(&mut s).iter().all(|i| i["status"] == "done"), "{:?}", queue(&mut s));
    let names = files_in(&dir.0);
    let first_name = s.project.item(first).unwrap().name.clone();
    assert!(names.contains(&format!("{first_name}.wav")), "{names:?}");
    assert!(names.contains(&"Second Cut.wav".to_string()), "{names:?}");
    assert!(names.contains(&"parts.wav".to_string()) && names.contains(&"parts_2.wav".to_string()), "{names:?}");
    let len = |f: &str| std::fs::metadata(dir.0.join(f)).unwrap().len();
    assert_eq!(len("parts_2.wav"), 44 + 12_000 * 4, "0.25 s of 16-bit stereo");
}

#[test]
fn queue_folder_paths_expand_home_and_take_either_separator() {
    let mut s = demo();
    let first = s.state.active_sequence.unwrap();
    let second = s.execute("file.newSequence", json!({"name": "Second Cut", "width": 640, "height": 360, "fps": 25})).unwrap()["sequence"].as_u64().unwrap();
    let preset = "Waveform Audio 48 kHz 16-bit";
    // a folder that does not exist yet, named by a trailing `\`: each sequence keeps its own name
    s.execute("export.queue.add", json!({"preset": preset, "path": "not-yet-made\\", "sequences": [first.0, second]})).unwrap();
    let paths: Vec<String> = queue(&mut s).iter().map(|i| i["path"].as_str().unwrap().to_string()).collect();
    assert!(paths.iter().any(|p| p.ends_with("Second Cut.wav")), "{paths:?}");
    if let Some(home) = crate::media_browser::std_home_dir() {
        s.execute("export.queue.add", json!({"preset": preset, "path": "~/Exports/", "sequence": first.0})).unwrap();
        let last = queue(&mut s).last().unwrap()["path"].as_str().unwrap().to_string();
        assert!(last.starts_with(&home), "{last}");
    }
}

#[test]
fn quick_export_uses_and_remembers_a_preset() {
    let mut s = demo();
    let dir = Scratch::new("quick");
    let r = s.execute("export.quick", json!({"path": dir.path("quick"), "range": "custom", "startSeconds": 0, "endSeconds": 0.25, "wait": true})).unwrap();
    assert_eq!(r["preset"], filmcraft_export::presets::DEFAULT_PRESET);
    assert_eq!(r["path"], dir.path("quick.mp4"));
    assert!(Path::new(&dir.path("quick.mp4")).exists());
    s.execute(
        "export.quick",
        json!({"preset": "Apple ProRes 422 LT", "path": dir.path("q2"), "range": "custom", "startSeconds": 0, "endSeconds": 0.1, "wait": true}),
    )
    .unwrap();
    let r = s.execute("export.quick", json!({"path": dir.path("q3"), "range": "custom", "startSeconds": 0, "endSeconds": 0.1, "wait": true})).unwrap();
    assert_eq!(r["preset"], "Apple ProRes 422 LT", "the last preset is remembered");
    assert!(Path::new(&dir.path("q3.mov")).exists());
}

#[test]
fn ranges_resolve_and_sidecar_captions_are_written() {
    let mut s = demo();
    let dir = Scratch::new("ranges");
    let fps = 24000.0 / 1001.0;
    let frames = |s: &mut Session, p: Value| s.execute("export.resolve", p).unwrap()["frames"].as_i64().unwrap();
    let whole = frames(&mut s, json!({"preset": "PNG Sequence", "range": "entire"}));
    let dur = s.active_sequence().unwrap().duration();
    assert_eq!(whole, (dur.seconds() * fps).ceil() as i64);
    s.execute("markers.markIn", json!({"seconds": 1.0})).unwrap();
    s.execute("markers.markOut", json!({"seconds": 2.0})).unwrap();
    let io = frames(&mut s, json!({"preset": "PNG Sequence", "range": "inOut"}));
    assert!((24..=26).contains(&io), "{io}");
    assert_eq!(frames(&mut s, json!({"preset": "PNG Sequence"})), io, "In/Out is the default");
    assert!(s.execute("export.resolve", json!({"range": "workArea"})).is_err(), "no work area");
    assert_eq!(frames(&mut s, json!({"preset": "Animated GIF 640×360", "range": "custom", "startSeconds": 0, "endSeconds": 2})), 30, "15 fps");
    let bare = frames(&mut s, json!({"preset": "Animated GIF 640×360", "startSeconds": 0, "endSeconds": 2}));
    assert_eq!(bare, 30, "start/end times without `range` are a custom range, not the In/Out or whole sequence");
    assert!(s.execute("export.resolve", json!({"startSeconds": 1})).is_err(), "a start without an end is an error");
    let res = s.execute("export.resolve", json!({"preset": "YouTube 2160p 4K Ultra HD"})).unwrap();
    assert_eq!(res["output"]["width"], 3840);
    assert!(res["summary"]["video"].as_str().unwrap().contains("3840x2160"));
    assert!(res["summary"]["estimated_bytes"].as_u64().unwrap() > 1_000_000);
    // caption sidecar next to the output
    s.execute("captions.add", json!({"seconds": 1.5, "durationSeconds": 1.0, "text": "Hello sidecar"})).unwrap();
    let out = dir.path("cap.wav");
    s.execute("file.exportMedia", json!({"preset": "Waveform Audio 48 kHz 16-bit", "path": out, "captionSidecar": "srt", "wait": true})).unwrap();
    let srt = std::fs::read_to_string(dir.path("cap.srt")).unwrap();
    // Timed from In at 1 s (the caption starts on frame 35), clipped to the export duration.
    let resolved = s.execute("export.resolve", json!({"preset": "Waveform Audio 48 kHz 16-bit"})).unwrap();
    let duration = filmcraft_captions::Tick(resolved["range"]["duration"].as_i64().unwrap());
    let timing = format!("00:00:00,460 --> {}", filmcraft_captions::format_clock(duration, ','));
    assert!(srt.contains("Hello sidecar") && srt.contains(&timing), "{srt}");
    s.execute("file.exportMedia", json!({"preset": "Waveform Audio 48 kHz 16-bit", "path": out, "captionSidecar": "vtt", "wait": true})).unwrap();
    assert!(std::fs::read_to_string(dir.path("cap.vtt")).unwrap().starts_with("WEBVTT"));
    // a bad preset name is a clean error
    assert!(s.execute("file.exportMedia", json!({"preset": "Nope", "path": out})).is_err());
}

#[test]
fn default_output_folder_persists_and_explicit_export_paths_take_precedence() {
    let mut s = demo();
    let dir = Scratch::new("default-output-folder");
    let preferred = dir.path("Shared Renders");
    let project = dir.path("Project");
    let explicit = dir.path("Explicit");
    std::fs::create_dir(&preferred).unwrap();
    s.path = Some(Path::new(&project).join("edit.fcproj").to_string_lossy().into_owned());
    let prefs_path = dir.0.join("preferences.json");
    s.prefs_path = Some(prefs_path.clone());
    let key = "general.defaultOutputFolder";
    s.execute("prefs.set", json!({"key": key, "value": format!(" {preferred} ")})).unwrap();
    s.prefs = crate::autosave::Preferences::load(&prefs_path);

    let resolve = |s: &mut Session, params: Value| {
        let output = s.execute("export.resolve", params).unwrap();
        PathBuf::from(output["settings"]["path"].as_str().unwrap())
    };
    assert_eq!(resolve(&mut s, json!({})).parent(), Some(Path::new(&preferred)));
    let explicit_path = Path::new(&explicit).join("cut.wav");
    assert_eq!(resolve(&mut s, json!({"path": explicit_path, "format": "wav"})), explicit_path);

    let quick = s.execute("export.quick", json!({"preset": "Waveform Audio 48 kHz 16-bit", "startSeconds": 0, "endSeconds": 0.1, "wait": true})).unwrap();
    let quick_path = Path::new(quick["path"].as_str().unwrap());
    assert_eq!(quick_path.parent(), Some(Path::new(&preferred)));
    assert!(quick_path.is_file());

    s.execute("prefs.set", json!({"key": key, "value": ""})).unwrap();
    assert_eq!(resolve(&mut s, json!({})).parent(), Some(Path::new(&project)));
}

#[test]
fn relative_default_output_folder_is_ignored() {
    let mut s = Session { path: Some("/projects/show/edit.fcproj".into()), ..Default::default() };
    for value in ["renders", "./renders", "~renders"] {
        s.execute("prefs.set", json!({"key": "general.defaultOutputFolder", "value": value})).unwrap();
        assert_eq!(crate::export_tools::configured_export_dir(&s), None, "{value}");
        assert_eq!(crate::export_tools::default_export_dir(&s), PathBuf::from("/projects/show"), "{value}");
    }
}

/// #1543: a caption that runs past the last clip used to stretch the export range, so the export
/// ended on black frames showing only that caption.
#[test]
fn captions_past_the_media_do_not_extend_the_export_range() {
    let mut s = demo();
    let frames = |s: &mut Session, p: Value| s.execute("export.resolve", p).unwrap()["frames"].as_i64().unwrap();
    let media_frames = frames(&mut s, json!({"preset": "PNG Sequence", "range": "entire"}));
    let media_end = s.active_sequence().unwrap().duration();
    s.execute("captions.add", json!({"seconds": media_end.seconds() - 0.5, "durationSeconds": 2.0, "text": "Past the end"})).unwrap();
    assert!(s.active_sequence().unwrap().duration() > media_end, "the caption runs past the last clip");
    assert_eq!(frames(&mut s, json!({"preset": "PNG Sequence"})), media_frames, "default range");
    assert_eq!(frames(&mut s, json!({"preset": "PNG Sequence", "range": "entire"})), media_frames, "Entire Sequence");
    let inspect = s.execute("sequence.inspect", json!({})).unwrap();
    assert_eq!(inspect["durationFrames"], media_frames, "durationFrames is the frames export renders");
}

/// Where no media is left after the export's start, the captions still export to their end: an In
/// point placed in captions that run past the last clip, and a sequence holding only captions.
#[test]
fn an_export_that_starts_past_the_media_runs_to_the_captions_end() {
    let frames = |s: &mut Session, p: Value| s.execute("export.resolve", p).unwrap()["frames"].as_i64().unwrap();
    let mut s = demo();
    let media_end = s.active_sequence().unwrap().duration();
    s.execute("captions.add", json!({"seconds": media_end.seconds() - 0.5, "durationSeconds": 2.0, "text": "Past the end"})).unwrap();
    let in_frame = s.active_sequence().unwrap().settings.frame_rate.frame_at(media_end) + 10;
    s.execute("markers.markIn", json!({"frame": in_frame})).unwrap();
    let resolved = s.execute("export.resolve", json!({"preset": "PNG Sequence"})).unwrap();
    assert!(resolved["frames"].as_i64().unwrap() > 1, "the In point exports the captions after it, not one frame: {resolved}");
    let end = resolved["range"]["start"].as_i64().unwrap() + resolved["range"]["duration"].as_i64().unwrap();
    assert_eq!(end, s.active_sequence().unwrap().duration().0, "to the captions' end");

    let mut s = demo();
    s.execute("file.newSequence", json!({"name": "Titles", "video": 1, "audio": 1})).unwrap();
    s.execute("captions.add", json!({"seconds": 0.0, "durationSeconds": 2.0, "text": "Only captions"})).unwrap();
    assert!(frames(&mut s, json!({"preset": "PNG Sequence"})) > 1, "a sequence of only captions exports them");
}

/// Export mode asks for a default folder as soon as it opens. With no saved project and no
/// HOME (the web build) this used to reach `std::env::temp_dir()`, which panics on wasm32 and
/// killed the web app whenever the Export tab was clicked.
#[test]
fn default_export_dir_never_needs_a_real_filesystem() {
    let s = Session::default();
    let d = crate::export_tools::default_export_dir(&s);
    assert!(!d.as_os_str().is_empty());
    // the shared temp-dir helper is what every former `std::env::temp_dir()` call goes through
    assert!(!crate::temp_dir().as_os_str().is_empty());
    // a saved project exports next to itself
    let s = Session { path: Some("/projects/show/edit.fcproj".into()), ..Default::default() };
    assert_eq!(crate::export_tools::default_export_dir(&s), std::path::PathBuf::from("/projects/show"));
}

#[test]
fn unknown_settings_keys_are_errors_not_ignored() {
    // A flat parameter put inside `settings` used to be dropped without a word: the export ran
    // without loudness normalization. A misspelt nested key was dropped the same way.
    let s = demo();
    let err = crate::export_tools::settings_from_params(&s, &json!({"format": "h264", "settings": {"loudnessLufs": -14}}), "file.exportMedia").unwrap_err();
    assert!(err.to_string().contains("`loudnessLufs`"), "{err}");
    let err = crate::export_tools::settings_from_params(&s, &json!({"settings": {"effects": {"loudness": {"targetLoudness": -14}}}}), "file.exportMedia")
        .unwrap_err();
    assert!(err.to_string().contains("`effects.loudness.targetLoudness`"), "{err}");
    // Both spellings of a snake_case field are known (#531), and null sets nothing.
    for key in ["target_lufs", "targetLufs"] {
        let (_, ok) = crate::export_tools::settings_from_params(
            &s,
            &json!({"settings": {"effects": {"loudness": {"enabled": true, key: -14}}, "captionSidecar": null}}),
            "file.exportMedia",
        )
        .unwrap();
        assert!(ok.effects.loudness.enabled);
        assert_eq!(ok.effects.loudness.target_lufs, -14.0, "{key}");
    }
}

#[test]
fn caption_sidecars_keep_only_the_exported_interval() {
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    use filmcraft_captions::{Document, Format};
    use filmcraft_media::MediaSource;
    use filmcraft_time::{TICKS_PER_SECOND, Tick};

    #[derive(Default)]
    struct MemoryFiles(Mutex<BTreeMap<String, Vec<u8>>>);
    impl crate::Services for MemoryFiles {
        fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
            self.0.lock().unwrap().get(path).cloned().ok_or_else(|| std::io::ErrorKind::NotFound.into())
        }
        fn write_file(&self, path: &str, bytes: &[u8]) -> std::io::Result<()> {
            self.0.lock().unwrap().insert(path.to_owned(), bytes.to_vec());
            Ok(())
        }
        fn export_in_memory(&self) -> bool {
            true
        }
    }

    fn session(text: &str) -> (Session, Arc<MemoryFiles>) {
        let files = Arc::new(MemoryFiles::default());
        files.0.lock().unwrap().insert("input.vtt".into(), text.as_bytes().to_vec());
        let mut s = Session::new(files.clone());
        s.execute("file.newSequence", json!({"name":"Caption range", "fps":25, "width":16, "height":16, "video":0, "audio":0})).unwrap();
        s.execute("captions.import", json!({"path":"input.vtt"})).unwrap();
        s.execute("markers.markIn", json!({"time":2 * TICKS_PER_SECOND})).unwrap();
        // The UI Out point includes that frame; the export range ends at exactly five seconds.
        s.execute("markers.markOut", json!({"time":5 * TICKS_PER_SECOND - TICKS_PER_SECOND / 25})).unwrap();
        (s, files)
    }

    fn sidecar(s: &mut Session, files: &MemoryFiles, format: Format, range: Value, duration: Tick) -> Document {
        let ext = format.extension();
        let mut params = json!({"format":"wav", "path":"output.wav", "captionSidecar":ext, "wait":true});
        params.as_object_mut().unwrap().extend(range.as_object().unwrap().clone());
        let result = s.execute("file.exportMedia", params).unwrap();
        assert_eq!(result["result"]["path"], "output.wav");
        assert!(result["result"]["bytes"].as_u64().is_some_and(|n| n > 0), "{result}");
        let wav = files.0.lock().unwrap().get("output.wav").unwrap().clone();
        let audio = filmcraft_media::wav::WavSource::parse("output.wav", wav.into()).unwrap();
        assert_eq!(audio.info().duration, duration, "exported audio duration");
        let bytes = files.0.lock().unwrap().get(&format!("output.{ext}")).unwrap().clone();
        let doc = filmcraft_captions::parse(&bytes, format).unwrap();
        assert!(doc.warnings.is_empty(), "{doc:?}");
        doc
    }

    // Every time is both a millisecond and an exact frame boundary at 25 fps.
    let fixture = "WEBVTT\n\nSTYLE\n::cue { color: yellow }\n\nREGION\nid:bottom\n\nNOTE original fixture\n\nbefore\n00:00:00.000 --> 00:00:01.000\nBefore\n\nin\n00:00:01.600 --> 00:00:02.400 line:90% align:center\n<v Ann>Crossing In\n\ninside\n00:00:03.000 --> 00:00:04.000\nInside\n\nout\n00:00:04.600 --> 00:00:05.400\nCrossing Out\n\nafter\n00:00:06.000 --> 00:00:07.000\nAfter\n";
    let (mut s, files) = session(fixture);
    let original = serde_json::to_value(&s.project).unwrap();
    let history = s.execute("history.list", json!({})).unwrap();
    let ticks = |tenths: i64| filmcraft_captions::Tick(tenths * (TICKS_PER_SECOND / 10));
    let expected = [(ticks(0), ticks(4), "Crossing In"), (ticks(10), ticks(20), "Inside"), (ticks(26), ticks(30), "Crossing Out")];
    for format in [Format::Srt, Format::WebVtt] {
        for range in [json!({"range":"custom", "startTime":2 * TICKS_PER_SECOND, "endTime":5 * TICKS_PER_SECOND}), json!({"range":"inOut"}), json!({})] {
            let doc = sidecar(&mut s, &files, format, range, ticks(30));
            let actual: Vec<_> = doc.cues.iter().map(|c| (c.start, c.end, c.text.as_str())).collect();
            assert_eq!(actual, expected, "{format:?}: exclude later cues and clip both crossing boundaries");
            if format == Format::WebVtt {
                assert_eq!(doc.cues[0].id.as_deref(), Some("in"));
                assert_eq!(doc.cues[0].speaker.as_deref(), Some("Ann"));
                assert_eq!(doc.cues[0].settings, "line:90% align:center");
                assert_eq!(doc.blocks, ["STYLE\n::cue { color: yellow }", "REGION\nid:bottom", "NOTE original fixture"]);
            }
        }
        let all = sidecar(&mut s, &files, format, json!({"range":"entire"}), ticks(70));
        let actual: Vec<_> = all.cues.iter().map(|c| (c.start, c.end, c.text.as_str())).collect();
        assert_eq!(
            actual,
            [
                (ticks(0), ticks(10), "Before"),
                (ticks(16), ticks(24), "Crossing In"),
                (ticks(30), ticks(40), "Inside"),
                (ticks(46), ticks(54), "Crossing Out"),
                (ticks(60), ticks(70), "After")
            ]
        );
        // A standalone caption export still exports the whole track even with sequence In/Out set.
        let path = format!("standalone.{}", format.extension());
        s.execute("captions.export", json!({"path":path})).unwrap();
        let standalone = filmcraft_captions::parse(files.0.lock().unwrap().get(&path).unwrap(), format).unwrap();
        assert_eq!(standalone, all);
    }
    assert_eq!(serde_json::to_value(&s.project).unwrap(), original, "export must not trim the project captions");
    assert_eq!(s.execute("history.list", json!({})).unwrap(), history);

    let (mut edge, edge_files) = session("WEBVTT\n\n00:00:01.000 --> 00:00:02.000\nEnds at In\n\n00:00:05.000 --> 00:00:06.000\nStarts at Out\n");
    for format in [Format::Srt, Format::WebVtt] {
        let doc = sidecar(&mut edge, &edge_files, format, json!({"range":"inOut"}), ticks(30));
        assert!(doc.cues.is_empty(), "half-open export excludes cues touching either boundary: {doc:?}");
    }
}

/// #1216: `maxThreads` reaches the export settings from the command parameters (CLI, MCP, control
/// channel), as a flat parameter or inside `settings`.
#[test]
fn max_threads_reaches_the_export_settings() {
    let session = Session::default();
    let settings_of = |params: Value| crate::export_tools::settings_from_params(&session, &params, "file.exportMedia").map(|(_, s)| s);
    assert_eq!(settings_of(json!({"format": "mjpeg", "path": "out.mov", "maxThreads": 2})).unwrap().max_threads, 2);
    assert_eq!(settings_of(json!({"format": "mjpeg", "path": "out.mov", "settings": {"maxThreads": 3}})).unwrap().max_threads, 3);
    assert_eq!(settings_of(json!({"format": "mjpeg", "path": "out.mov"})).unwrap().max_threads, 0, "all cores unless asked");
    assert!(settings_of(json!({"format": "mjpeg", "path": "out.mov", "maxThreads": -1})).is_err(), "a negative count is refused");
    assert!(settings_of(json!({"format": "mjpeg", "path": "out.mov", "settings": {"maxThread": 2}})).is_err(), "a misspelt setting is refused, not ignored");
}

#[test]
fn cqp_multipass_spatial_aq_and_lookahead_flat_params_reach_export_settings() {
    filmcraft_export::register_cqp_probe(filmcraft_export::Format::Hevc, || true);
    let session = Session::default();
    let settings_of = |params: Value| crate::export_tools::settings_from_params(&session, &params, "file.exportMedia").map(|(_, s)| s);

    let cqp = settings_of(json!({"format": "hevc", "path": "out.mp4", "bitrateMode": "cqp", "qp": 21})).unwrap();
    assert_eq!(cqp.bitrate_mode, filmcraft_export::BitrateMode::Cqp);
    assert_eq!(cqp.qp, Some(21));

    let vbr = settings_of(json!({
        "format": "hevc",
        "path": "out.mp4",
        "bitrateMode": "vbr1Pass",
        "multipass": true,
        "spatialAq": true,
        "lookahead": 12
    }))
    .unwrap();
    assert!(vbr.multipass);
    assert!(vbr.spatial_aq);
    assert_eq!(vbr.lookahead, Some(12));

    let implied_cqp = settings_of(json!({"format": "hevc", "path": "out.mp4", "qp": 28})).unwrap();
    assert_eq!(implied_cqp.bitrate_mode, filmcraft_export::BitrateMode::Cqp);
    assert_eq!(implied_cqp.qp, Some(28));
}

// ---------------------------------------------------------------------------------------------
// Version Number (`versionNumber`): a version ending in the export file name
// ---------------------------------------------------------------------------------------------

/// A short WAV export with `extra` parameters, to the name the app picks unless `extra` has a `path`.
fn short_wav(extra: Value) -> Value {
    let mut p = json!({"format": "wav", "range": "custom", "startSeconds": 0, "endSeconds": 0.25});
    for (k, v) in extra.as_object().unwrap() {
        p[k] = v.clone();
    }
    p
}

/// A short WAV export to `path` with `extra` parameters.
fn wav(path: String, extra: Value) -> Value {
    let mut p = short_wav(extra);
    p["path"] = json!(path);
    p
}

/// The name and the version number of the file at `path`, as the version ending is read.
fn version_of(path: &str) -> (String, Option<u32>) {
    let name = Path::new(path).file_name().unwrap().to_string_lossy().to_string();
    let (stem, _) = crate::export_version::stem_and_extension(&name);
    let (base, ending) = crate::export_version::split(stem);
    (base.to_string(), ending.map(|e| e.number))
}

fn wait_for_job(s: &mut Session, job: &Value) {
    let job = s.jobs.iter().find(|j| Some(j.id) == job.as_u64()).unwrap();
    let start = std::time::Instant::now();
    while !job.progress.finished.load(std::sync::atomic::Ordering::Relaxed) {
        assert!(start.elapsed() < std::time::Duration::from_secs(30));
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// An automatic version number is free only when the caption file the export writes beside it is too: a caption file
/// of that name stays as it is.
#[test]
fn an_automatic_version_number_skips_a_taken_caption_file() {
    let mut s = demo();
    s.execute("captions.add", json!({"seconds": 0.0, "durationSeconds": 0.2, "text": "Hello sidecar"})).unwrap();
    let dir = Scratch::new("version-sidecar");
    std::fs::write(dir.path("clip_r1.srt"), b"keep").unwrap();
    let out = s.execute("file.exportMedia", wav(dir.path("clip.wav"), json!({"versionNumber": true, "captionSidecar": "srt", "wait": true}))).unwrap();
    assert_eq!(out["path"], json!(dir.path("clip_r2.wav")), "{out}");
    assert_eq!(std::fs::read(dir.path("clip_r1.srt")).unwrap(), b"keep");
    assert!(std::fs::read_to_string(dir.path("clip_r2.srt")).unwrap().contains("Hello sidecar"));
}

/// With `versionNumber: true` the export takes the next free version of its name: the files that
/// are there stay as they are, every export gets a higher name, also two that are started before
/// either has written its file. Without the parameter the path is used as it is.
#[test]
fn export_with_a_version_number_never_writes_over_a_file() {
    let mut s = demo();
    let dir = Scratch::new("version-auto");
    std::fs::write(dir.path("clip.wav"), b"keep").unwrap();
    std::fs::write(dir.path("clip_r2.wav"), b"keep too").unwrap();
    let first = s.execute("file.exportMedia", wav(dir.path("clip.wav"), json!({"versionNumber": true, "wait": true}))).unwrap();
    assert_eq!(first["path"], json!(dir.path("clip_r3.wav")), "{first}");
    assert_eq!(first["versionNumber"], json!(3), "{first}");
    assert!(std::fs::metadata(dir.path("clip_r3.wav")).is_ok_and(|m| m.len() > 8), "the export wrote the file it names");
    assert_eq!(std::fs::read(dir.path("clip.wav")).unwrap(), b"keep");
    assert_eq!(std::fs::read(dir.path("clip_r2.wav")).unwrap(), b"keep too");
    let second = s.execute("file.exportMedia", wav(dir.path("clip.wav"), json!({"versionNumber": true, "wait": true}))).unwrap();
    assert!(second["versionNumber"].as_u64() > first["versionNumber"].as_u64(), "{second}");
    assert!(Path::new(second["path"].as_str().unwrap()).exists(), "{second}");
    // two exports started one after the other: the first file is not there yet when the second is named
    let a = s.execute("file.exportMedia", wav(dir.path("clip.wav"), json!({"versionNumber": true}))).unwrap();
    let b = s.execute("file.exportMedia", wav(dir.path("clip.wav"), json!({"versionNumber": true}))).unwrap();
    assert!(a["versionNumber"].as_u64() > second["versionNumber"].as_u64(), "{a}");
    assert!(b["versionNumber"].as_u64() > a["versionNumber"].as_u64(), "{a} {b}");
    assert_ne!(a["path"], b["path"]);
    wait_for_job(&mut s, &a["job"]);
    wait_for_job(&mut s, &b["job"]);
    assert!(Path::new(a["path"].as_str().unwrap()).exists() && Path::new(b["path"].as_str().unwrap()).exists());
    assert_eq!(std::fs::read(dir.path("clip.wav")).unwrap(), b"keep");
    assert_eq!(files_in(&dir.0).len(), 6, "{:?}", files_in(&dir.0));
    // without the parameter nothing changes: the path is the one that was given
    let plain = s.execute("file.exportMedia", wav(dir.path("clip.wav"), json!({"wait": true}))).unwrap();
    assert_eq!(plain["path"], json!(dir.path("clip.wav")), "{plain}");
    assert!(plain.get("versionNumber").is_none(), "{plain}");
    let off = s.execute("file.exportMedia", wav(dir.path("clip.wav"), json!({"versionNumber": false, "wait": true}))).unwrap();
    assert_eq!(off["path"], json!(dir.path("clip.wav")), "{off}");
    assert_eq!(files_in(&dir.0).len(), 6, "{:?}", files_in(&dir.0));
}

/// The count can miss a name (here one written in another Unicode form, which some file systems
/// take for the same file). Every name is still checked before it is used, so the file under that
/// name is not written over.
#[test]
fn a_version_the_count_misses_is_not_written_over() {
    let mut s = demo();
    let dir = Scratch::new("version-missed");
    // the export is named with one composed letter, the file with the letter and its accent
    std::fs::write(dir.path("e\u{301}_r1.wav"), b"keep").unwrap();
    let out = s.execute("file.exportMedia", wav(dir.path("\u{e9}.wav"), json!({"versionNumber": true, "wait": true}))).unwrap();
    let written = out["path"].as_str().unwrap();
    assert!(version_of(written).1.is_some() && Path::new(written).exists(), "{out}");
    assert_eq!(std::fs::read(dir.path("e\u{301}_r1.wav")).unwrap(), b"keep", "{out}");
}

/// A name that has a version ending keeps one ending: its number is replaced, its letter is kept.
/// A typed number is used as it is; on a file that exists the result says so.
#[test]
fn a_name_with_a_version_ending_gets_its_number_replaced() {
    let mut s = demo();
    let dir = Scratch::new("version-replace");
    let mut export = |name: &str, version: Value| s.execute("file.exportMedia", wav(dir.path(name), json!({"versionNumber": version, "wait": true}))).unwrap();
    let r = export("clip_r2.wav", json!(true));
    assert_eq!(r["path"], json!(dir.path("clip_r3.wav")), "{r}");
    let v = export("clip_v2.wav", json!(true));
    assert_eq!(v["path"], json!(dir.path("clip_v3.wav")), "the name stays in its own family: {v}");
    let again = export("clip_r2.wav", json!(true));
    assert_eq!(again["path"], json!(dir.path("clip_r4.wav")), "{again}");
    // a typed number
    let typed = export("clip.wav", json!(7));
    assert_eq!((typed["path"].clone(), typed["versionNumber"].clone()), (json!(dir.path("clip_r7.wav")), json!(7)), "{typed}");
    assert_eq!(typed["warnings"], json!([]), "{typed}");
    let typed_v = export("clip_v2.wav", json!(7));
    assert_eq!(typed_v["path"], json!(dir.path("clip_v7.wav")), "{typed_v}");
    // a typed number on a file that is there replaces it, as an export does today, and says so
    let before = files_in(&dir.0);
    std::fs::write(dir.path("clip_r7.wav"), b"old").unwrap();
    let over = export("clip.wav", json!(7));
    assert_eq!(over["path"], json!(dir.path("clip_r7.wav")), "{over}");
    assert_eq!(over["warnings"], json!(["replaces the existing file clip_r7.wav"]), "{over}");
    assert!(std::fs::metadata(dir.path("clip_r7.wav")).is_ok_and(|m| m.len() > 8));
    assert_eq!(files_in(&dir.0), before);
    assert_eq!(before, ["clip_r3.wav", "clip_r4.wav", "clip_r7.wav", "clip_v3.wav", "clip_v7.wav"]);
}

/// Only `true`, `false` and a whole number from 1 to 9999 are version numbers, and an image
/// sequence numbers its own files: everything else is refused before anything is written or
/// queued, by every command that takes `versionNumber`.
#[test]
fn bad_version_numbers_and_image_sequences_are_refused() {
    let mut s = demo();
    let dir = Scratch::new("version-refused");
    for command in ["file.exportMedia", "export.quick", "export.queue.add", "export.resolve"] {
        for bad in [json!(0), json!(10000), json!(-1), json!(1.5), json!("x"), json!([2])] {
            let e = s.execute(command, wav(dir.path("clip.wav"), json!({"versionNumber": bad, "wait": true})));
            assert!(e.as_ref().is_err_and(|e| e.to_string().contains("versionNumber")), "{command} with {bad}: {e:?}");
        }
        let stills = json!({"path": dir.path("still.png"), "format": "png", "range": "custom", "startSeconds": 0, "endSeconds": 0.1, "scale": 0.125,
            "versionNumber": true, "wait": true});
        let e = s.execute(command, stills);
        assert!(e.as_ref().is_err_and(|e| e.to_string().contains("Version Number is for single files")), "{command}: {e:?}");
    }
    assert_eq!(files_in(&dir.0), Vec::<String>::new());
    assert_eq!(queue(&mut s), Vec::<Value>::new());
}

/// An export that is refused as it starts keeps no version number: the next export of the name takes the number the
/// refused one would have had, so no number is left out.
#[test]
fn an_export_that_does_not_start_keeps_no_version_number() {
    let mut s = demo();
    let dir = Scratch::new("version-failed-start");
    // H.265 has no encoder in the tests: the export is refused as it starts
    let p = json!({"format": "hevc", "path": dir.path("clip.mp4"), "range": "custom", "startSeconds": 0, "endSeconds": 0.25, "versionNumber": true});
    let asked = s.execute("export.resolve", p.clone()).unwrap();
    assert!(asked["versionNumber"].is_u64(), "premise: the name gets a number: {asked}");
    for command in ["file.exportMedia", "export.quick"] {
        let e = s.execute(command, p.clone()).unwrap_err().to_string();
        assert!(e.contains("not available"), "premise: {command} did not start: {e}");
        assert_eq!(s.execute("export.resolve", p.clone()).unwrap()["path"], asked["path"], "after {command}: the number is still free");
    }
}

/// A queued export that is taken off the queue gives its automatic version number back: nothing will write that name.
#[test]
fn a_queued_export_taken_off_the_queue_gives_its_version_number_back() {
    let mut s = demo();
    let dir = Scratch::new("version-queue-remove");
    let add = |s: &mut Session| {
        s.execute("export.queue.add", wav(dir.path("clip.wav"), json!({"versionNumber": true}))).unwrap();
        let item = queue(s).pop().unwrap();
        (item["id"].as_u64().unwrap(), item["path"].as_str().unwrap().to_string())
    };
    let (id, first) = add(&mut s);
    s.execute("export.queue.remove", json!({"id": id})).unwrap();
    let (_, again) = add(&mut s);
    assert_eq!(again, first, "the removed item's name is free again");
    s.execute("export.queue.clear", json!({"all": true})).unwrap();
    assert_eq!(queue(&mut s).len(), 0, "premise: the queue is empty");
    let (_, third) = add(&mut s);
    assert_eq!(third, first, "and so is the name of an item cleared off the queue");
}

/// A cancelled versioned export whose file another queued export writes since is not retried under a renamed file,
/// which would lose its version ending: it is refused as a typed number another export holds is.
#[test]
fn a_retried_versioned_export_whose_name_is_taken_is_refused() {
    let mut s = demo();
    let dir = Scratch::new("version-retry");
    let add = |s: &mut Session| {
        s.execute("export.queue.add", wav(dir.path("clip.wav"), json!({"versionNumber": 2}))).unwrap();
        queue(s).pop().unwrap()["id"].as_u64().unwrap()
    };
    let first = add(&mut s);
    s.execute("export.queue.cancel", json!({"id": first})).unwrap();
    add(&mut s);
    let e = s.execute("export.queue.retry", json!({"id": first})).unwrap_err().to_string();
    assert!(e.contains("clip_r2.wav is taken since"), "{e}");
    assert!(queue(&mut s).iter().all(|item| version_of(item["path"].as_str().unwrap()).1 == Some(2)), "no file name lost its version ending");

    // an export started at once with an automatic number takes the name of a cancelled typed item
    let mut s = demo();
    let dir = Scratch::new("version-retry-at-once");
    let typed = |s: &mut Session, number: u32| {
        s.execute("export.queue.add", wav(dir.path("clip.wav"), json!({"versionNumber": number}))).unwrap();
        let item = queue(s).pop().unwrap();
        (item["id"].clone(), item["path"].as_str().unwrap().to_string())
    };
    let (id, path) = typed(&mut s, 1);
    s.execute("export.queue.cancel", json!({"id": id})).unwrap();
    let out = s.execute("file.exportMedia", wav(dir.path("clip.wav"), json!({"versionNumber": true, "wait": true}))).unwrap();
    assert_eq!(out["path"], json!(path), "premise: the automatic export took the number");
    let finished = std::fs::read(&path).unwrap();
    let e = s.execute("export.queue.retry", json!({"id": id, "start": true, "wait": true})).unwrap_err().to_string();
    assert!(e.contains("clip_r1.wav is taken since"), "{e}");
    assert_eq!(std::fs::read(&path).unwrap(), finished);

    // a file made at a typed name since is replaced, and the retry says so; the item's own file needs no warning
    let (id, path) = typed(&mut s, 3);
    s.execute("export.queue.cancel", json!({"id": id})).unwrap();
    std::fs::write(&path, b"made meanwhile").unwrap();
    let retried = s.execute("export.queue.retry", json!({"id": id})).unwrap();
    assert_eq!(retried["warnings"], json!(["replaces the existing file clip_r3.wav"]), "{retried}");
    s.execute("export.queue.start", json!({"wait": true})).unwrap();
    let again = s.execute("export.queue.retry", json!({"id": id})).unwrap();
    assert_eq!(again["warnings"], json!([]), "{again}");
}

/// A typed number that `add` accepted over a file an earlier export of the session made is still accepted by `retry`.
#[test]
fn a_typed_version_accepted_over_an_earlier_export_can_be_retried() {
    let mut s = demo();
    let dir = Scratch::new("version-retry-earlier");
    s.execute("file.exportMedia", wav(dir.path("clip.wav"), json!({"versionNumber": true, "wait": true}))).unwrap();
    s.execute("export.queue.add", wav(dir.path("clip.wav"), json!({"versionNumber": 1}))).unwrap();
    let id = queue(&mut s).pop().unwrap()["id"].clone();
    s.execute("export.queue.start", json!({"wait": true})).unwrap();
    let retried = s.execute("export.queue.retry", json!({"id": id, "start": true, "wait": true})).unwrap();
    assert_eq!(queue(&mut s).pop().unwrap()["status"], json!("done"), "{retried}");
}

/// A queued export with an automatic version number whose file was made while it waited writes nothing over it: the
/// item fails and says why.
#[test]
fn a_queued_automatic_version_does_not_write_over_a_file_made_while_it_waited() {
    let mut s = demo();
    let dir = Scratch::new("version-queue-late-file");
    s.execute("export.queue.add", wav(dir.path("clip.wav"), json!({"versionNumber": true}))).unwrap();
    let item = queue(&mut s).pop().unwrap();
    let path = item["path"].as_str().unwrap().to_string();
    std::fs::write(&path, b"made meanwhile").unwrap();
    s.execute("export.queue.start", json!({"wait": true})).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"made meanwhile");
    let item = queue(&mut s).pop().unwrap();
    assert_eq!(item["status"], json!("failed"), "{item}");
}

/// A queued export with an automatic version number that has run is retried under its own name: the file it wrote is
/// its own, not one made while it waited.
#[test]
fn a_finished_automatic_version_can_be_retried() {
    let mut s = demo();
    let dir = Scratch::new("version-queue-retry-own");
    s.execute("export.queue.add", wav(dir.path("clip.wav"), json!({"versionNumber": true}))).unwrap();
    let id = queue(&mut s).pop().unwrap()["id"].as_u64().unwrap();
    s.execute("export.queue.start", json!({"wait": true})).unwrap();
    let item = queue(&mut s).pop().unwrap();
    assert_eq!(item["status"], json!("done"), "premise: it ran: {item}");
    let path = item["path"].as_str().unwrap().to_string();
    std::fs::write(&path, b"written before the retry").unwrap();
    s.execute("export.queue.retry", json!({"id": id, "start": true, "wait": true})).unwrap();
    let item = queue(&mut s).pop().unwrap();
    assert_eq!((item["status"].clone(), item["path"].clone()), (json!("done"), json!(path)), "{item}");
    assert_ne!(std::fs::read(&path).unwrap(), b"written before the retry", "the retry wrote its file again");
}

/// An automatic version number is free only when every file the export writes is: a queued export's caption file, the
/// channel files of an OP-Atom MXF on disk, and a caption file made while the export waited are all kept.
#[test]
fn an_automatic_version_number_needs_every_file_of_the_export_free() {
    let mut s = demo();
    s.execute("captions.add", json!({"seconds": 0.0, "durationSeconds": 0.2, "text": "Hello sidecar"})).unwrap();
    let dir = Scratch::new("version-all-files");
    // two queued exports of one name in two formats write one caption file name unless their numbers differ
    let sidecar = |s: &mut Session, name: &str, format: &str| {
        let mut p = wav(dir.path(name), json!({"captionSidecar": "srt", "versionNumber": true}));
        p["format"] = json!(format);
        let added = s.execute("export.queue.add", p).unwrap();
        let path = added["items"].as_array().unwrap().last().unwrap()["path"].as_str().unwrap().to_string();
        Path::new(&path).with_extension("srt")
    };
    let (first, second) = (sidecar(&mut s, "clip.wav", "wav"), sidecar(&mut s, "clip.aif", "aiff"));
    assert_ne!(first, second, "the second export took the first one's caption file");
    s.execute("export.queue.clear", json!({"all": true})).unwrap();

    // a channel file of an OP-Atom export is there: its number is taken
    let channel = filmcraft_export::opatom_audio_paths(&dir.path("atom_r1.mxf"), 2).swap_remove(1);
    std::fs::write(&channel, b"keep").unwrap();
    let mut p = wav(dir.path("atom.mxf"), json!({"versionNumber": true}));
    p["format"] = json!("mxf-opatom");
    let atom = s.execute("export.resolve", p).unwrap();
    assert!(atom["versionNumber"].as_u64() > Some(1), "{atom}");

    // a caption file made while the export waited is left as it is
    let added = s.execute("export.queue.add", wav(dir.path("late.wav"), json!({"versionNumber": true, "captionSidecar": "srt"}))).unwrap();
    let late = Path::new(added["items"][0]["path"].as_str().unwrap()).with_extension("srt");
    std::fs::write(&late, b"made meanwhile").unwrap();
    s.execute("export.queue.start", json!({"wait": true})).unwrap();
    assert_eq!(std::fs::read(&late).unwrap(), b"made meanwhile");
    assert_eq!(queue(&mut s)[0]["status"], json!("failed"));
}

/// Two ways of writing one folder are one folder: queued exports of one name through either take different
/// automatic numbers, and both are written.
#[test]
fn an_automatic_version_number_counts_one_folder_however_it_is_written() {
    let mut s = demo();
    let dir = Scratch::new("version-folder-forms");
    let other = dir.0.join(".").join("clip.wav").to_string_lossy().to_string();
    s.execute("export.queue.add", wav(dir.path("clip.wav"), json!({"versionNumber": true}))).unwrap();
    s.execute("export.queue.add", wav(other, json!({"versionNumber": true}))).unwrap();
    let numbers: Vec<Value> = queue(&mut s).iter().map(|item| item["versionNumber"].clone()).collect();
    assert_ne!(numbers[0], numbers[1], "{numbers:?}");
    s.execute("export.queue.start", json!({"wait": true})).unwrap();
    assert!(queue(&mut s).iter().all(|item| item["status"] == json!("done")), "{:?}", queue(&mut s));
}

/// A file made at a queued automatic export's name after the last check, as it is opened, is not written over: the
/// file is created only if it is not there. A retry checks again.
#[test]
fn a_queued_automatic_version_is_created_only_where_no_file_is() {
    use std::collections::BTreeSet;
    use std::sync::{Arc, Mutex};

    /// Files of a host that holds the exports itself. `late` names a file another writer makes after every check.
    #[derive(Default)]
    struct Host {
        late: Mutex<Option<String>>,
        replaced: Mutex<BTreeSet<String>>,
        created: Mutex<BTreeSet<String>>,
    }
    impl crate::Services for Host {
        fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
            if self.created.lock().unwrap().contains(path) { Ok(b"file".to_vec()) } else { Err(std::io::ErrorKind::NotFound.into()) }
        }
        fn write_file(&self, path: &str, _: &[u8]) -> std::io::Result<()> {
            self.replaced.lock().unwrap().insert(path.to_owned());
            Ok(())
        }
        fn write_file_new(&self, path: &str, _: &[u8]) -> std::io::Result<()> {
            if self.late.lock().unwrap().as_deref() == Some(path) || !self.created.lock().unwrap().insert(path.to_owned()) {
                return Err(std::io::ErrorKind::AlreadyExists.into());
            }
            Ok(())
        }
        fn exclusive_writes(&self, _dir: &str) -> bool {
            true
        }
        fn export_in_memory(&self) -> bool {
            true
        }
        fn list_dir(&self, _dir: &str) -> Option<std::io::Result<Vec<String>>> {
            Some(Ok(Vec::new()))
        }
    }
    let host = Arc::new(Host::default());
    let mut s = Session::new(host.clone());
    s.execute("file.newSequence", json!({"name": "Host", "fps": 25, "width": 16, "height": 16, "video": 0, "audio": 1})).unwrap();
    let name = format!("/exports/late-{}.wav", std::process::id());
    let added = s.execute("export.queue.add", wav(name, json!({"versionNumber": true}))).unwrap();
    let (id, path) = (added["added"][0].clone(), added["items"][0]["path"].as_str().unwrap().to_string());
    *host.late.lock().unwrap() = Some(path.clone());
    s.execute("export.queue.start", json!({"wait": true})).unwrap();
    assert_eq!(queue(&mut s)[0]["status"], json!("failed"), "{:?}", queue(&mut s));
    s.execute("export.queue.retry", json!({"id": id, "start": true, "wait": true})).unwrap();
    assert_eq!(queue(&mut s)[0]["status"], json!("failed"), "{:?}", queue(&mut s));
    assert!(host.replaced.lock().unwrap().is_empty(), "written over: {:?}", host.replaced.lock().unwrap());
    // with the name free the export is written, and a retry of the finished export writes its own file again
    *host.late.lock().unwrap() = None;
    s.execute("export.queue.retry", json!({"id": id, "start": true, "wait": true})).unwrap();
    assert_eq!(queue(&mut s)[0]["status"], json!("done"), "{:?}", queue(&mut s));
    assert!(host.created.lock().unwrap().contains(&path));
    s.execute("export.queue.retry", json!({"id": id, "start": true, "wait": true})).unwrap();
    assert_eq!(queue(&mut s)[0]["status"], json!("done"), "{:?}", queue(&mut s));
}

/// Files of a host like the browser's: it holds the exports itself and adds a file only if none is there, except in
/// its project storage (`/opfs`), where it cannot. `written` are files written over whatever was there. Its folders are
/// compared as paths: on Windows the engine hands them with `\` ([`crate::export_tools::expand_home`]), which the
/// browser build never does.
#[derive(Default)]
struct BrowserFiles {
    /// The caption files offered for download.
    published: std::sync::Mutex<Vec<String>>,
    /// A path whose file cannot be written.
    refused: std::sync::Mutex<Option<String>>,
    written: std::sync::Mutex<std::collections::BTreeSet<String>>,
    created: std::sync::Mutex<std::collections::BTreeSet<String>>,
    /// The names in every folder.
    names: Vec<String>,
}

impl crate::Services for BrowserFiles {
    fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
        if self.created.lock().unwrap().contains(path) { Ok(b"file".to_vec()) } else { Err(std::io::ErrorKind::NotFound.into()) }
    }
    fn write_file(&self, path: &str, _: &[u8]) -> std::io::Result<()> {
        self.written.lock().unwrap().insert(path.to_owned());
        Ok(())
    }
    fn write_file_new(&self, path: &str, _: &[u8]) -> std::io::Result<()> {
        if !self.exclusive_writes(&Path::new(path).parent().unwrap().to_string_lossy()) {
            return Err(std::io::ErrorKind::Unsupported.into());
        }
        if self.refused.lock().unwrap().as_deref() == Some(path) {
            return Err(std::io::Error::other("the storage is full"));
        }
        if !self.created.lock().unwrap().insert(path.to_owned()) {
            return Err(std::io::ErrorKind::AlreadyExists.into());
        }
        Ok(())
    }
    fn publish_export_sidecar(&self, path: &str) {
        self.published.lock().unwrap().push(path.to_owned());
    }
    fn remove_file(&self, path: &str) -> std::io::Result<()> {
        self.created.lock().unwrap().remove(path).then_some(()).ok_or_else(|| std::io::ErrorKind::NotFound.into())
    }
    fn exclusive_writes(&self, dir: &str) -> bool {
        !Path::new(dir).starts_with("/opfs")
    }
    fn export_in_memory(&self) -> bool {
        true
    }
    fn list_dir(&self, _dir: &str) -> Option<std::io::Result<Vec<String>>> {
        Some(Ok(self.names.clone()))
    }
}

/// A browser session whose project is saved in its project storage, with one sequence of sound.
fn browser_session(host: std::sync::Arc<BrowserFiles>) -> Session {
    let mut s = Session::new(host);
    s.execute("file.newSequence", json!({"name": "Host", "fps": 25, "width": 16, "height": 16, "video": 0, "audio": 1})).unwrap();
    s.path = Some("/opfs/projects/Movie.fcproj".into());
    s
}

/// The highest version of a name is found wherever the folder's listing has it: after 20,000 other files too.
#[test]
fn an_automatic_version_number_reads_the_whole_folder() {
    let names = (0..20_000).map(|n| format!("other{n}.txt")).chain(["clip_r42.wav".to_string()]).collect();
    let mut s = browser_session(std::sync::Arc::new(BrowserFiles { names, ..Default::default() }));
    let out = s.execute("export.resolve", wav("/exports/clip.wav".into(), json!({"versionNumber": true}))).unwrap();
    assert_eq!(out["versionNumber"], json!(43), "{out}");
}

/// A typed version number says every file the export replaces, not only the media: its caption file too, when the
/// sequence has captions to write there.
#[test]
fn a_typed_version_number_names_the_caption_file_it_replaces() {
    let mut s = demo();
    let dir = Scratch::new("version-typed-sidecar");
    std::fs::write(dir.path("clip_r7.srt"), b"old").unwrap();
    let ask = |s: &mut Session, command: &str| {
        s.execute(command, wav(dir.path("clip.wav"), json!({"versionNumber": 7, "captionSidecar": "srt", "wait": true}))).unwrap()["warnings"].clone()
    };
    assert_eq!(ask(&mut s, "export.resolve"), json!([]), "without captions no caption file is written");
    s.execute("captions.add", json!({"seconds": 0.0, "durationSeconds": 0.2, "text": "Hello sidecar"})).unwrap();
    for command in ["export.resolve", "export.queue.add", "file.exportMedia"] {
        assert_eq!(ask(&mut s, command), json!(["replaces the existing file clip_r7.srt"]), "{command}");
        s.execute("export.queue.clear", json!({"all": true})).unwrap();
    }
}

/// The disk, where the file named here is made by someone else just after it was seen to be free.
struct LateFile(std::sync::Mutex<Option<String>>);
impl crate::Services for LateFile {
    fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
        crate::FsServices.read_file(path)
    }
    fn write_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        crate::FsServices.write_file(path, data)
    }
    fn write_file_new(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        crate::FsServices.write_file_new(path, data)
    }
    fn remove_file(&self, path: &str) -> std::io::Result<()> {
        crate::FsServices.remove_file(path)
    }
    fn file_size(&self, path: &str) -> std::io::Result<u64> {
        let size = crate::FsServices.file_size(path);
        if size.is_err() && self.0.lock().unwrap().as_deref() == Some(path) {
            std::fs::write(path, b"made meanwhile")?;
        }
        size
    }
}

/// A file another program makes at the automatic name after the export looked for a free one is not written over by an
/// export started at once: the export fails, and takes back the caption file it wrote first.
#[test]
fn an_automatic_version_started_at_once_is_created_only_where_no_file_is() {
    let dir = Scratch::new("version-direct-late-file");
    for (command, name) in [("file.exportMedia", "direct"), ("export.quick", "quick")] {
        let late = dir.path(&format!("{name}_r1.wav"));
        let mut s = Session::new(std::sync::Arc::new(LateFile(std::sync::Mutex::new(Some(late.clone())))));
        s.execute("file.newSequence", json!({"name": "Host", "fps": 25, "width": 16, "height": 16, "video": 0, "audio": 1})).unwrap();
        s.execute("captions.add", json!({"seconds": 0.0, "durationSeconds": 0.2, "text": "Hello sidecar"})).unwrap();
        let mut export = || {
            let started = s.execute(command, wav(dir.path(&format!("{name}.wav")), json!({"versionNumber": true, "captionSidecar": "srt", "wait": true})));
            // `export.quick` answers with its job, which holds the outcome
            let outcome = s.jobs.last().and_then(|job| job.result.lock().unwrap().clone());
            (started, outcome)
        };
        let (started, outcome) = export();
        assert!(matches!(outcome, Some(Err(_))), "{command}: {started:?} {outcome:?}");
        assert_eq!(started.is_err(), command == "file.exportMedia", "{command}: {started:?}");
        assert_eq!(std::fs::read(&late).unwrap(), b"made meanwhile", "{command}");
        assert!(!Path::new(&dir.path(&format!("{name}_r1.srt"))).exists(), "{command}: the caption file of the failed export is left");
        // the next export is written, and keeps its caption file
        let (started, outcome) = export();
        assert!(matches!(outcome, Some(Ok(_))), "{command}: {started:?} {outcome:?}");
        for file in ["wav", "srt"] {
            assert!(Path::new(&dir.path(&format!("{name}_r2.{file}"))).exists(), "{command}: no {file}");
        }
    }
}

/// A queued export with an automatic version number is made only where no file is, which the browser cannot do in its
/// project storage. Named by the app beside a project kept there, it goes to the downloads folder instead, as a bin
/// export does, and is made there only where no file is.
#[test]
fn a_queued_automatic_version_beside_a_project_in_browser_storage_goes_to_the_downloads() {
    let host = std::sync::Arc::new(BrowserFiles::default());
    let mut s = browser_session(host.clone());
    let added = s.execute("export.queue.add", short_wav(json!({"versionNumber": true}))).unwrap();
    let path = added["items"][0]["path"].as_str().unwrap().to_string();
    assert_eq!(Path::new(&path).parent(), Some(Path::new("/exports")), "{added}");
    assert!(added["items"][0]["versionNumber"].is_u64(), "{added}");
    s.execute("export.queue.start", json!({"wait": true})).unwrap();
    assert_eq!(queue(&mut s)[0]["status"], json!("done"), "{:?}", queue(&mut s));
    assert!(host.created.lock().unwrap().contains(&path), "made only where none is: {:?}", host.created.lock().unwrap());
    assert!(host.written.lock().unwrap().is_empty(), "written over: {:?}", host.written.lock().unwrap());
}

/// A `path` in the browser's project storage for a queued automatic version is refused when it is added, with the
/// reason, and nothing is queued: the export could write over a file made there after the check. A typed number and no
/// number are queued there as before.
#[test]
fn a_queued_automatic_version_into_browser_storage_is_refused() {
    let host = std::sync::Arc::new(BrowserFiles::default());
    let mut s = browser_session(host);
    // the folder as the engine writes it, with the host's separators
    let renders = crate::export_tools::expand_home("/opfs/renders");
    for path in ["/opfs/renders/clip.wav", "/opfs/renders/"] {
        let e = s.execute("export.queue.add", wav(path.into(), json!({"versionNumber": true}))).unwrap_err().to_string();
        assert!(e.contains(&renders) && e.contains("exclusively"), "{path}: {e}");
    }
    assert!(queue(&mut s).is_empty());
    for version in [json!(4), json!(false)] {
        let added = s.execute("export.queue.add", wav("/opfs/renders/clip.wav".into(), json!({"versionNumber": version}))).unwrap();
        let path = added["items"].as_array().unwrap().last().unwrap()["path"].as_str().unwrap().to_string();
        assert_eq!(Path::new(&path).parent(), Some(Path::new("/opfs/renders")), "{version}: {added}");
    }
    let plain = s.execute("export.queue.add", short_wav(json!({}))).unwrap();
    let path = plain["items"].as_array().unwrap().last().unwrap()["path"].as_str().unwrap().to_string();
    assert_eq!(Path::new(&path).parent(), Some(Path::new("/opfs/projects")), "no number, the app's own name stays beside the project: {plain}");
}

/// A bin export holds its file's plain name; a queued export of that name with a version number writes another file,
/// so it is queued.
#[test]
fn a_versioned_export_of_a_bin_jobs_name_is_queued() {
    let dir = Scratch(crate::media_test_util::tmp_dir("bin-queue-versioned-name"));
    let mut s = Session::default();
    let clip = s.execute("file.newBarsAndTone", json!({"name": "Shot", "width": 64, "height": 36, "seconds": 0.25})).unwrap()["item"].clone();
    s.execute("file.newSequenceFromClip", json!({"items": [clip.clone()]})).unwrap();
    let bin = s.execute("file.newBinFromSelection", json!({"items": [clip], "name": "Shots"})).unwrap()["bin"].clone();
    let added = s.execute("export.queue.addBin", json!({"bin": bin, "path": dir.0, "format": "wav"})).unwrap();
    let held = added["items"][0]["path"].as_str().unwrap().to_string();
    let plain = s.execute("export.queue.add", json!({"path": held, "format": "wav"})).unwrap_err();
    assert!(plain.to_string().contains("overlaps output reserved by bin export"), "premise: {plain}");
    for version in [json!(3), json!(true)] {
        let queued = s.execute("export.queue.add", json!({"path": held, "format": "wav", "versionNumber": version})).unwrap();
        let path = queued["items"].as_array().unwrap().last().unwrap()["path"].as_str().unwrap().to_string();
        assert_ne!(path, held, "{queued}");
    }
    assert_eq!(queue(&mut s).len(), 3);
}

/// A name that fits without the version ending and not with it is refused before anything starts, with the reason;
/// it is not reported as started and then failed when the file is made.
#[test]
fn a_name_too_long_with_its_version_ending_is_refused() {
    let mut s = demo();
    let dir = Scratch::new("version-long-name");
    // 254 bytes with its extension: a file name may have 255, and the shortest version ending adds three
    let name = format!("{}.wav", "n".repeat(250));
    let e = s.execute("file.exportMedia", wav(dir.path(&name), json!({"versionNumber": true, "wait": true})));
    assert!(e.as_ref().is_err_and(|e| e.to_string().contains("too long")), "{e:?}");
    assert_eq!(files_in(&dir.0), Vec::<String>::new(), "nothing is written");
    let plain = s.execute("file.exportMedia", wav(dir.path(&name), json!({"versionNumber": false, "wait": true}))).unwrap();
    assert!(Path::new(plain["path"].as_str().unwrap()).exists(), "premise: the name fits without the ending: {plain}");
}

/// Two queued exports of one name take two versions instead of today's `_2`, and both are written.
/// A typed number that a queued export holds is refused. Several ranges in one add keep the
/// queue's own number in front of the version ending.
#[test]
fn queued_exports_of_one_name_take_different_versions() {
    let mut s = demo();
    let dir = Scratch::new("version-queue");
    let paths = |s: &mut Session| -> Vec<String> { queue(s).iter().map(|i| i["path"].as_str().unwrap().to_string()).collect() };
    let a = s.execute("export.queue.add", wav(dir.path("clip.wav"), json!({"versionNumber": true}))).unwrap();
    let b = s.execute("export.queue.add", wav(dir.path("clip.wav"), json!({"versionNumber": true}))).unwrap();
    assert_eq!((a["warnings"].clone(), b["warnings"].clone()), (json!([]), json!([])), "no item was renamed: {a} {b}");
    let queued = paths(&mut s);
    let (first, second) = (version_of(&queued[0]), version_of(&queued[1]));
    assert_eq!((first.0.as_str(), second.0.as_str()), ("clip", "clip"), "{queued:?}");
    assert!(first.1.is_some() && second.1 > first.1, "{queued:?}");
    assert_eq!(b["items"][1]["path"], json!(queued[1]), "the result names the final path: {b}");
    assert_eq!(b["items"][1]["versionNumber"].as_u64(), second.1.map(u64::from), "{b}");
    // the number the first one holds, typed: refused, and nothing is queued
    let e = s.execute("export.queue.add", wav(dir.path("clip.wav"), json!({"versionNumber": first.1}))).unwrap_err().to_string();
    assert!(e.contains("another queued export writes") && e.contains("choose another number"), "{e}");
    assert_eq!(queue(&mut s).len(), 2);
    s.execute("export.queue.start", json!({"wait": true})).unwrap();
    assert!(queued.iter().all(|p| Path::new(p).exists()), "{queued:?} of {:?}", files_in(&dir.0));
    assert_eq!(files_in(&dir.0).len(), 2);
    // several ranges of one add: `_2` first (as today), then the version
    let many = s
        .execute(
            "export.queue.add",
            json!({"path": dir.path("set.wav"), "format": "wav", "ranges": [{"startSeconds": 0, "endSeconds": 0.25}, {"startSeconds": 1, "endSeconds": 1.25}],
                "versionNumber": true}),
        )
        .unwrap();
    assert_eq!(many["warnings"], json!([]), "{many}");
    let queued = paths(&mut s);
    let (one, two) = (version_of(&queued[2]), version_of(&queued[3]));
    assert_eq!((one.0.as_str(), two.0.as_str()), ("set", "set_2"), "{queued:?}");
    assert!(one.1.is_some() && two.1.is_some(), "{queued:?}");
    // an add that is refused for its second item queues nothing at all: `clip_2_r5.wav` is held
    s.execute("export.queue.add", wav(dir.path("clip_2.wav"), json!({"versionNumber": 5}))).unwrap();
    let e = s.execute(
        "export.queue.add",
        json!({"path": dir.path("clip.wav"), "format": "wav", "ranges": [{"startSeconds": 0, "endSeconds": 0.25}, {"startSeconds": 1, "endSeconds": 1.25}],
            "versionNumber": 5}),
    );
    assert!(e.as_ref().is_err_and(|e| e.to_string().contains("clip_2_r5.wav")), "{e:?}");
    assert_eq!(queue(&mut s).len(), 5);
    // a name with a version ending keeps that one, behind the item's number; without a version number it is part of the name
    for (name, version, expected) in [
        ("cut_r2.wav", json!(true), ["cut_r3.wav", "cut_2_r3.wav"]),
        ("cut_r2.wav", json!(7), ["cut_r7.wav", "cut_2_r7.wav"]),
        ("cut-V2.wav", json!(9), ["cut-V9.wav", "cut_2-V9.wav"]),
        ("cut_r2.wav", json!(false), ["cut_r2.wav", "cut_r2_2.wav"]),
    ] {
        let ranges = json!([{"startSeconds": 0, "endSeconds": 0.25}, {"startSeconds": 1, "endSeconds": 1.25}]);
        let held = queue(&mut s).len();
        s.execute("export.queue.add", json!({"path": dir.path(name), "format": "wav", "ranges": ranges, "versionNumber": version})).unwrap();
        assert_eq!(paths(&mut s)[held..], expected.map(|file| dir.path(file)), "{name} with {version}");
    }
}

/// `export.resolve` names the file the export would write and writes nothing; the export that
/// follows writes exactly that file.
#[test]
fn resolve_names_the_path_the_export_writes() {
    let mut s = demo();
    let dir = Scratch::new("version-resolve");
    std::fs::write(dir.path("clip.wav"), b"keep").unwrap();
    let p = wav(dir.path("clip.wav"), json!({"versionNumber": true, "wait": true}));
    let asked = s.execute("export.resolve", p.clone()).unwrap();
    assert_eq!((asked["path"].clone(), asked["versionNumber"].clone()), (json!(dir.path("clip_r2.wav")), json!(2)), "{asked}");
    assert_eq!(s.execute("export.resolve", p.clone()).unwrap()["path"], asked["path"], "asking does not use the number up");
    assert_eq!(files_in(&dir.0), ["clip.wav"], "asking writes nothing");
    let written = s.execute("file.exportMedia", p.clone()).unwrap();
    assert_eq!(written["path"], asked["path"], "{written}");
    let next = s.execute("export.resolve", p).unwrap();
    assert!(next["versionNumber"].as_u64() > asked["versionNumber"].as_u64(), "{next}");
    // Quick Export the same
    let q = json!({"preset": filmcraft_export::presets::DEFAULT_PRESET, "path": dir.path("quick"), "range": "custom", "startSeconds": 0, "endSeconds": 0.25,
        "versionNumber": true, "wait": true});
    let asked = s.execute("export.resolve", q.clone()).unwrap();
    let quick = s.execute("export.quick", q).unwrap();
    assert_eq!(quick["path"], asked["path"], "{quick}");
    assert_eq!(quick["versionNumber"], asked["versionNumber"], "{quick}");
    assert_eq!(version_of(quick["path"].as_str().unwrap()), ("quick".to_string(), Some(1)), "{quick}");
    assert!(Path::new(quick["path"].as_str().unwrap()).exists(), "{quick}");
    // without the parameter the path is the plain one
    let plain = s.execute("export.resolve", wav(dir.path("clip.wav"), json!({}))).unwrap();
    assert_eq!(plain["path"], json!(dir.path("clip.wav")), "{plain}");
    assert!(plain.get("versionNumber").is_none(), "{plain}");
}

/// A bin's exports are named by the app, so the setting puts a version ending on each of them too, `versionNumber`
/// decides over it, and stills, which number their own files, get none from the setting and are refused when asked.
#[test]
fn a_bin_export_follows_the_version_number_setting() {
    let dir = Scratch::new("version-bin");
    std::fs::write(dir.path("Shot_r1.wav"), b"keep").unwrap();
    let mut s = Session::default();
    let bin = s.execute("file.newBin", json!({"name": "Shots"})).unwrap()["bin"].clone();
    for _ in 0..2 {
        s.execute("file.newBarsAndTone", json!({"bin": bin, "name": "Shot", "width": 64, "height": 36, "seconds": 0.125})).unwrap();
    }
    s.execute("prefs.set", json!({"key": "media.exportVersionNumber", "value": true})).unwrap();
    let add = |s: &mut Session, extra: Value| {
        let mut p = json!({"bin": bin, "path": dir.0, "format": "wav"});
        for (k, v) in extra.as_object().unwrap() {
            p[k] = v.clone();
        }
        s.execute("export.queue.addBin", p)
    };
    let versions = |added: &Value| -> Vec<(String, Option<u32>)> {
        added["items"].as_array().unwrap().iter().map(|item| version_of(item["path"].as_str().unwrap())).collect()
    };
    let added = add(&mut s, json!({})).unwrap();
    assert_eq!(versions(&added), [("Shot".to_string(), Some(2)), ("Shot".to_string(), Some(3))], "{added}");
    assert_eq!(added["items"][1]["versionNumber"], json!(3), "{added}");
    let ran = s.execute("export.queue.start", json!({"wait": true})).unwrap();
    assert!(ran["items"].as_array().unwrap().iter().all(|item| item["status"] == "done"), "{ran}");
    assert_eq!(files_in(&dir.0), ["Shot_r1.wav", "Shot_r2.wav", "Shot_r3.wav"]);
    assert_eq!(std::fs::read(dir.path("Shot_r1.wav")).unwrap(), b"keep");

    // a retry keeps the file that was written and takes the next number, not a name without one
    let first = ran["items"][0]["id"].clone();
    let retried = s.execute("export.queue.retry", json!({"id": first, "start": true, "wait": true})).unwrap();
    assert_eq!((versions(&retried)[0].clone(), retried["items"][0]["versionNumber"].clone()), (("Shot".to_string(), Some(4)), json!(4)), "{retried}");
    assert_eq!(retried["items"][0]["status"], "done", "{retried}");
    s.execute("export.queue.clear", json!({"all": true})).unwrap();

    let plain = add(&mut s, json!({"versionNumber": false})).unwrap();
    assert!(versions(&plain).iter().all(|(_, number)| number.is_none()), "{plain}");
    s.execute("export.queue.clear", json!({"all": true})).unwrap();
    let stills = add(&mut s, json!({"format": "png"})).unwrap();
    assert!(versions(&stills).iter().all(|(_, number)| number.is_none()), "{stills}");
    s.execute("export.queue.clear", json!({"all": true})).unwrap();

    // refused before anything is queued: stills, a number that is none, a typed number with a file or for two items
    for extra in [json!({"format": "png", "versionNumber": true}), json!({"versionNumber": "x"}), json!({"versionNumber": 2}), json!({"versionNumber": 9})] {
        let refused = add(&mut s, extra.clone());
        assert!(refused.is_err(), "{extra}: {refused:?}");
        assert_eq!(queue(&mut s), Vec::<Value>::new(), "{extra}");
    }

    // a cancelled item keeps its typed name for a retry, so the same number is refused
    let bin = s.execute("file.newBin", json!({"name": "One"})).unwrap()["bin"].clone();
    s.execute("file.newBarsAndTone", json!({"bin": bin, "name": "Solo", "width": 64, "height": 36, "seconds": 0.125})).unwrap();
    let typed = json!({"bin": bin, "path": dir.0, "format": "wav", "versionNumber": 5});
    let added = s.execute("export.queue.addBin", typed.clone()).unwrap();
    assert_eq!(versions(&added), [("Solo".to_string(), Some(5))], "{added}");
    s.execute("export.queue.cancel", json!({"id": added["added"][0]})).unwrap();
    let refused = s.execute("export.queue.addBin", typed);
    assert!(refused.as_ref().is_err_and(|error| error.to_string().contains("another queued export writes Solo_r5.wav")), "{refused:?}");
    assert_eq!(queue(&mut s).len(), 1);
}

/// Settings ▸ Media ▸ "Add version number to export file names": names the app picks itself (no
/// `path`, or a `path` that is only a folder) get a version ending. A file path a command passes
/// is used as it is, `versionNumber: false` wins, and an image sequence is left alone.
#[test]
fn the_setting_versions_names_the_app_picks() {
    let mut s = demo();
    let dir = Scratch::new("version-setting");
    // a saved project exports next to itself: the folder the app picks is the scratch folder
    s.path = Some(dir.path("edit.fcproj"));
    let off = s.execute("export.resolve", short_wav(json!({}))).unwrap();
    let plain = off["path"].as_str().unwrap().to_string();
    assert!(Path::new(&plain).starts_with(&dir.0), "{plain}");
    assert_eq!(version_of(&plain).1, None, "the setting is off: {plain}");
    assert_eq!(s.execute("prefs.get", json!({"key": "media.exportVersionNumber"})).unwrap(), json!(false));
    s.execute("prefs.set", json!({"key": "media.exportVersionNumber", "value": true})).unwrap();
    let on = s.execute("export.resolve", short_wav(json!({}))).unwrap();
    assert_eq!(version_of(on["path"].as_str().unwrap()), (version_of(&plain).0, Some(1)), "{on}");
    assert_eq!(on["versionNumber"], json!(1), "{on}");
    let folder = s.execute("export.resolve", short_wav(json!({"path": format!("{}/", dir.0.to_string_lossy())}))).unwrap();
    assert_eq!(folder["path"], on["path"], "a path that is only a folder: {folder}");
    // a file path a command passes is used as it is
    let named = s.execute("export.resolve", wav(dir.path("named.wav"), json!({}))).unwrap();
    assert_eq!(named["path"], json!(dir.path("named.wav")), "{named}");
    assert!(named.get("versionNumber").is_none(), "{named}");
    // unless it asks for a version, and `false` always wins
    let asked = s.execute("export.resolve", wav(dir.path("named.wav"), json!({"versionNumber": true}))).unwrap();
    assert_eq!(asked["path"], json!(dir.path("named_r1.wav")), "{asked}");
    let refused = s.execute("export.resolve", short_wav(json!({"versionNumber": false}))).unwrap();
    assert_eq!(refused["path"], json!(plain), "{refused}");
    // an image sequence is not refused because of the setting, and gets no version
    let stills = s.execute("export.resolve", json!({"format": "png", "range": "custom", "startSeconds": 0, "endSeconds": 0.1})).unwrap();
    assert_eq!(version_of(stills["path"].as_str().unwrap()).1, None, "{stills}");
    assert!(stills.get("versionNumber").is_none(), "{stills}");
    // the commands that export follow the setting as `export.resolve` says
    let queued = s.execute("export.queue.add", short_wav(json!({}))).unwrap();
    assert_eq!(queued["items"][0]["path"], on["path"], "{queued}");
    assert_eq!(files_in(&dir.0), Vec::<String>::new(), "nothing was written");
}

/// The caption file of a queued automatic version belongs to its export: a run that fails takes it back, so a retry
/// can write it, and a finished one offers it for download. That holds for an MCC with a packet on every frame, which is
/// written without a caption track too.
fn check_caption_file_of_a_queued_version(captions: bool, options: Value) {
    let host = std::sync::Arc::new(BrowserFiles::default());
    let mut s = browser_session(host.clone());
    s.execute("sequence.settings", json!({"fps": 29.97})).unwrap();
    if captions {
        s.execute("captions.add", json!({"seconds": 0.0, "durationSeconds": 0.2, "text": "Hello sidecar"})).unwrap();
    }
    let mut p = wav("/exports/clip.wav".into(), options);
    p["versionNumber"] = json!(true);
    let added = s.execute("export.queue.add", p.clone()).unwrap();
    let (id, path) = (added["added"][0].clone(), added["items"][0]["path"].as_str().unwrap().to_string());
    let caption_file = Path::new(&path).with_extension(p["captionSidecar"].as_str().unwrap()).to_string_lossy().to_string();
    *host.refused.lock().unwrap() = Some(path.clone());
    s.execute("export.queue.start", json!({"wait": true})).unwrap();
    let item = queue(&mut s).remove(0);
    assert!(item["error"].as_str().is_some_and(|error| error.contains("the storage is full")), "premise: the media could not be written: {item}");
    assert!(host.created.lock().unwrap().is_empty(), "the failed export left {:?}", host.created.lock().unwrap());
    assert!(host.published.lock().unwrap().is_empty(), "the failed export offered {:?}", host.published.lock().unwrap());
    *host.refused.lock().unwrap() = None;
    s.execute("export.queue.retry", json!({"id": id, "start": true, "wait": true})).unwrap();
    let item = queue(&mut s).remove(0);
    assert_eq!(item["status"], json!("done"), "{item}");
    assert_eq!(*host.published.lock().unwrap(), std::slice::from_ref(&caption_file));
    let created: Vec<String> = host.created.lock().unwrap().iter().cloned().collect();
    assert_eq!(created, [caption_file, path]);
}

#[test]
fn a_queued_version_publishes_or_takes_back_its_caption_file() {
    check_caption_file_of_a_queued_version(true, json!({"captionSidecar": "srt"}));
}

#[test]
fn a_queued_version_publishes_or_takes_back_an_mcc_without_captions() {
    check_caption_file_of_a_queued_version(false, json!({"captionSidecar": "mcc", "captionSidecarEveryFrame": true}));
}

/// An export started at once on a host that holds the exports is written as every other one there is, also in the
/// project storage, which cannot add a file only if it is new.
#[test]
fn an_automatic_version_started_at_once_is_written_to_browser_storage() {
    for command in ["file.exportMedia", "export.quick"] {
        let host = std::sync::Arc::new(BrowserFiles::default());
        let mut s = browser_session(host.clone());
        let out = s.execute(command, wav("/opfs/renders/clip.wav".into(), json!({"versionNumber": true, "wait": true}))).unwrap();
        let path = out["path"].as_str().unwrap();
        assert!(host.written.lock().unwrap().contains(path), "{command}: {out} {:?}", s.jobs.last().map(|job| job.to_json()));
    }
}

/// A queued automatic version that is cancelled before it wrote anything leaves no empty file, and its retry makes the
/// file only where none is again.
#[test]
fn a_cancelled_automatic_version_leaves_no_empty_file() {
    let mut s = demo();
    let dir = Scratch::new("version-queue-cancel");
    // a GIF is written in one piece after its last frame
    let p =
        json!({"path": dir.path("clip.gif"), "format": "gif", "range": "custom", "startSeconds": 0, "endSeconds": 4, "scale": 0.125, "versionNumber": true});
    let added = s.execute("export.queue.add", p).unwrap();
    let (id, path) = (added["added"][0].clone(), added["items"][0]["path"].as_str().unwrap().to_string());
    s.execute("export.queue.start", json!({})).unwrap();
    s.execute("export.queue.cancel", json!({"id": id, "wait": true})).unwrap();
    assert_eq!(queue(&mut s)[0]["status"], json!("cancelled"), "premise: {:?}", queue(&mut s));
    assert_eq!(files_in(&dir.0), Vec::<String>::new());
    std::fs::write(&path, b"made meanwhile").unwrap();
    s.execute("export.queue.retry", json!({"id": id, "start": true, "wait": true})).unwrap();
    assert_eq!(queue(&mut s)[0]["status"], json!("failed"), "{:?}", queue(&mut s));
    assert_eq!(std::fs::read(&path).unwrap(), b"made meanwhile");
    std::fs::remove_file(&path).unwrap();
    s.execute("export.queue.retry", json!({"id": id, "start": true, "wait": true})).unwrap();
    assert_eq!(queue(&mut s)[0]["status"], json!("done"), "{:?}", queue(&mut s));
    assert!(std::fs::metadata(&path).is_ok_and(|m| m.len() > 0));
}

/// An automatic number is never the name of an export started at once with a typed number or a plain path, whether that
/// export has written its file yet or not.
#[test]
fn an_automatic_version_goes_past_the_file_a_running_export_writes() {
    let rows = [
        ("file.exportMedia", "clip.gif", json!({"versionNumber": 2})),
        ("export.quick", "clip.gif", json!({"versionNumber": 2})),
        ("file.exportMedia", "clip_r2.gif", json!({})),
    ];
    for (command, name, more) in rows {
        let mut s = demo();
        let dir = Scratch::new("version-beside-running");
        std::fs::write(dir.path("clip.gif"), b"keep").unwrap();
        // a GIF is written in one piece after its last frame
        let gif = |name: &str, more: &Value| {
            let mut p = json!({"path": dir.path(name), "format": "gif", "range": "custom", "startSeconds": 0, "endSeconds": 4, "scale": 0.125});
            p.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            p
        };
        let running = s.execute(command, gif(name, &more)).unwrap();
        assert_eq!(running["path"], json!(dir.path("clip_r2.gif")), "premise: {running}");
        let automatic = json!({"versionNumber": true});
        let resolved = s.execute("export.resolve", gif("clip.gif", &automatic)).unwrap();
        assert_ne!(resolved["path"], running["path"], "{command} {more}");
        let queued = s.execute("export.queue.add", gif("clip.gif", &automatic)).unwrap();
        assert_ne!(queued["items"][0]["path"], running["path"], "{command} {more}");
        s.execute("jobs.cancel", json!({"job": running["job"]})).unwrap();
        wait_for_job(&mut s, &running["job"]);
    }
}

/// A typed number whose export failed without a file is free for an automatic one again.
#[test]
fn a_failed_export_lets_go_of_its_typed_version_number() {
    let mut s = demo();
    let dir = Scratch::new("version-typed-failed");
    // H.265 has no encoder in the tests
    let hevc = |version: Value| json!({"format": "hevc", "path": dir.path("clip.mp4"), "range": "custom", "startSeconds": 0, "endSeconds": 0.25, "wait": true, "versionNumber": version});
    let failed = s.execute("file.exportMedia", hevc(json!(1)));
    assert!(failed.as_ref().is_err_and(|e| e.to_string().contains("not available")), "premise: {failed:?}");
    assert_eq!(files_in(&dir.0), Vec::<String>::new(), "premise");
    let resolved = s.execute("export.resolve", hevc(json!(true))).unwrap();
    assert_eq!(resolved["path"], json!(dir.path("clip_r1.mp4")));
}

/// On disk a queued automatic version is made only where no file is, also when the file there was made after the look
/// at the start of the item.
#[test]
fn a_queued_automatic_version_on_disk_keeps_a_file_made_as_it_starts() {
    let dir = Scratch::new("version-queue-create-new");
    let disk = std::sync::Arc::new(LateFile(std::sync::Mutex::new(None)));
    let mut s = Session::new(disk.clone());
    s.execute("file.newSequence", json!({"name": "Host", "fps": 25, "width": 16, "height": 16, "video": 0, "audio": 1})).unwrap();
    let added = s.execute("export.queue.add", wav(dir.path("clip.wav"), json!({"versionNumber": true}))).unwrap();
    let path = added["items"][0]["path"].as_str().unwrap().to_string();
    *disk.0.lock().unwrap() = Some(path.clone());
    s.execute("export.queue.start", json!({"wait": true})).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"made meanwhile");
    assert_eq!(queue(&mut s)[0]["status"], json!("failed"), "{:?}", queue(&mut s));
}

/// A queued automatic version that is refused as it starts leaves no empty file, so its retry is refused for the same
/// reason and not because of a file of its own.
#[test]
fn a_queued_automatic_version_that_does_not_start_leaves_no_file() {
    let mut s = demo();
    let dir = Scratch::new("version-queue-no-encoder");
    // H.265 has no encoder in the tests
    let p = json!({"format": "hevc", "path": dir.path("clip.mp4"), "range": "custom", "startSeconds": 0, "endSeconds": 0.25, "versionNumber": true});
    let id = s.execute("export.queue.add", p).unwrap()["added"][0].clone();
    s.execute("export.queue.start", json!({"wait": true})).unwrap();
    for _ in 0..2 {
        let item = queue(&mut s).remove(0);
        assert!(item["error"].as_str().is_some_and(|error| error.contains("not available")), "{item}");
        assert_eq!(files_in(&dir.0), Vec::<String>::new());
        s.execute("export.queue.retry", json!({"id": id, "start": true, "wait": true})).unwrap();
    }
}

/// The length of a name is counted as the system counts it: macOS and Windows take 255 UTF-16 units, others 255 bytes.
#[test]
fn a_version_number_fits_a_long_name_that_is_not_ascii() {
    let mut s = demo();
    let dir = Scratch::new("version-long-japanese");
    let name = |letters: usize| dir.path(&format!("{}.wav", "\u{3042}".repeat(letters)));
    for version in [json!(true), json!(7)] {
        // 90 letters are 270 bytes
        let long = s.execute("file.exportMedia", wav(name(90), json!({"versionNumber": version, "wait": true})));
        if cfg!(any(target_os = "macos", windows)) {
            assert!(long.as_ref().is_ok_and(|out| Path::new(out["path"].as_str().unwrap()).exists()), "{long:?}");
        } else {
            assert!(long.as_ref().is_err_and(|e| e.to_string().contains("too long")), "{long:?}");
        }
        let too_long = s.execute("file.exportMedia", wav(name(250), json!({"versionNumber": version, "wait": true})));
        assert!(too_long.as_ref().is_err_and(|e| e.to_string().contains("too long")), "{too_long:?}");
    }
}

/// Every file the export writes must fit with the version ending: the channel files of an OP-Atom MXF and the caption
/// file have longer names than the file itself. A caption file that is not written does not count.
#[test]
fn a_version_number_must_fit_the_names_beside_the_file_too() {
    let mut s = demo();
    let dir = Scratch::new("version-long-beside");
    let resolve = |s: &mut Session, version: &Value, more: Value| {
        let mut p = json!({"range": "custom", "startSeconds": 0, "endSeconds": 0.25, "versionNumber": version});
        p.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        s.execute("export.resolve", p)
    };
    let too_long = |r: &crate::Result<Value>| r.as_ref().is_err_and(|e| e.to_string().contains("too long"));
    // `_r1.mxf` makes 254, `_r1_A1.mxf` 257; `_r1.wav` makes 255, `_r1.ttml` 256
    let atom = |audio: bool| json!({"path": dir.path(&format!("{}.mxf", "n".repeat(247))), "format": "mxf-opatom", "audio": audio});
    let captioned = json!({"path": dir.path(&format!("{}.wav", "n".repeat(248))), "format": "wav", "captionSidecar": "ttml"});
    for version in [json!(true), json!(1)] {
        let sound = resolve(&mut s, &version, atom(true));
        assert!(too_long(&sound), "{sound:?}");
        let silent = resolve(&mut s, &version, atom(false));
        assert!(silent.is_ok(), "{silent:?}");
        let plain = resolve(&mut s, &version, captioned.clone());
        assert!(plain.is_ok(), "no captions, no caption file: {plain:?}");
    }
    s.execute("captions.add", json!({"seconds": 0.0, "durationSeconds": 0.2, "text": "Hello sidecar"})).unwrap();
    for version in [json!(true), json!(1)] {
        let with_captions = resolve(&mut s, &version, captioned.clone());
        assert!(too_long(&with_captions), "{with_captions:?}");
    }
}

/// A typed number is refused for the queue when another queued export writes any of its files, here the caption file;
/// so is the retry of an export whose caption file another one has since. Without captions there is no such file.
#[test]
fn a_typed_version_number_keeps_off_a_queued_caption_file() {
    let mut s = demo();
    let dir = Scratch::new("version-typed-queued-caption");
    let add = |s: &mut Session, name: &str, format: &str| {
        let mut p = wav(dir.path(name), json!({"versionNumber": 2, "captionSidecar": "srt"}));
        p["format"] = json!(format);
        s.execute("export.queue.add", p)
    };
    add(&mut s, "clip.aif", "aiff").unwrap();
    let beside = add(&mut s, "clip.wav", "wav");
    assert!(beside.is_ok(), "no captions, no caption file: {beside:?}");
    s.execute("export.queue.clear", json!({"all": true})).unwrap();

    s.execute("captions.add", json!({"seconds": 0.0, "durationSeconds": 0.2, "text": "Hello sidecar"})).unwrap();
    let first = add(&mut s, "clip.aif", "aiff").unwrap()["added"][0].clone();
    let refused = add(&mut s, "clip.wav", "wav");
    assert!(refused.as_ref().is_err_and(|e| e.to_string().contains("another queued export writes clip_r2.srt; choose another number")), "{refused:?}");
    assert_eq!(queue(&mut s).len(), 1);
    // a cancelled export lets go of its files; once another one has them it is not retried over them
    s.execute("export.queue.cancel", json!({"id": first})).unwrap();
    add(&mut s, "clip.wav", "wav").unwrap();
    let retried = s.execute("export.queue.retry", json!({"id": first}));
    assert!(retried.as_ref().is_err_and(|e| e.to_string().contains("clip_r2.srt is taken since")), "{retried:?}");
}

/// An output folder written with `..` behind a folder that is not there yet is the folder the export makes its files
/// in: the versions there are counted, and a typed number names the file it replaces.
#[test]
fn a_version_number_sees_the_files_behind_a_folder_that_is_not_there_yet() {
    let mut s = demo();
    let dir = Scratch::new("version-unmade-folder");
    std::fs::create_dir(dir.0.join("renders")).unwrap();
    std::fs::write(dir.path("renders/clip_r1.wav"), b"keep").unwrap();
    let through = dir.path("new/../renders/clip.wav");
    let typed = s.execute("export.resolve", wav(through.clone(), json!({"versionNumber": 1}))).unwrap();
    assert_eq!(typed["warnings"], json!(["replaces the existing file clip_r1.wav"]), "{typed}");
    let out = s.execute("file.exportMedia", wav(through, json!({"versionNumber": true, "wait": true}))).unwrap();
    assert_eq!(out["versionNumber"], json!(2), "{out}");
    assert_eq!(files_in(&dir.0.join("renders")), ["clip_r1.wav", "clip_r2.wav"]);
    assert_eq!(std::fs::read(dir.path("renders/clip_r1.wav")).unwrap(), b"keep");
}

/// A folder whose files cannot be listed may hold a higher version: the automatic number is refused with the reason,
/// not counted from nothing.
#[cfg(unix)]
#[test]
fn an_automatic_version_number_is_refused_in_a_folder_that_cannot_be_listed() {
    use std::os::unix::fs::PermissionsExt;

    let mut s = demo();
    let dir = Scratch::new("version-unlisted");
    let drop_box = dir.0.join("drop");
    std::fs::create_dir(&drop_box).unwrap();
    std::fs::write(drop_box.join("clip_r5.wav"), b"keep").unwrap();
    std::fs::set_permissions(&drop_box, std::fs::Permissions::from_mode(0o333)).unwrap();
    // the superuser lists every folder
    let unlisted = std::fs::read_dir(&drop_box).is_err();
    let out = s.execute("export.resolve", wav(dir.path("drop/clip.wav"), json!({"versionNumber": true})));
    std::fs::set_permissions(&drop_box, std::fs::Permissions::from_mode(0o755)).unwrap();
    if unlisted {
        assert!(out.as_ref().is_err_and(|e| e.to_string().contains("the output folder cannot be read")), "{out:?}");
    }
    // a folder that is not there yet has no versions
    let new = s.execute("export.resolve", wav(dir.path("new/clip.wav"), json!({"versionNumber": true}))).unwrap();
    assert_eq!(new["versionNumber"], json!(1), "{new}");
}

/// A cancelled bin export keeps its files' names for a retry. A queued export whose name the app picks, with a `_N` or
/// an automatic version number, goes past them; it is not refused for a name nobody asked for.
#[test]
fn a_name_the_queue_picks_goes_past_a_cancelled_bin_export() {
    let dir = Scratch(crate::media_test_util::tmp_dir("bin-queue-cancelled-name"));
    let mut s = Session::default();
    let bin_of = |s: &mut Session, name: &str| {
        let clip = s.execute("file.newBarsAndTone", json!({"name": name, "width": 64, "height": 36, "seconds": 0.25})).unwrap()["item"].clone();
        s.execute("file.newSequenceFromClip", json!({"items": [clip.clone()]})).unwrap();
        s.execute("file.newBinFromSelection", json!({"items": [clip], "name": name})).unwrap()["bin"].clone()
    };
    let last = |out: &Value| Path::new(out["items"].as_array().unwrap().last().unwrap()["path"].as_str().unwrap()).file_name().unwrap().to_owned();
    let cancelled = |s: &mut Session, bin: Value| {
        let added = s.execute("export.queue.addBin", json!({"bin": bin, "path": dir.0, "format": "wav"})).unwrap();
        s.execute("export.queue.cancel", json!({"id": added["added"][0]})).unwrap();
        last(&added)
    };
    let shot = bin_of(&mut s, "Shot");
    let version = bin_of(&mut s, "Take_r1");
    let plain = json!({"path": dir.path("Shot.wav"), "format": "wav"});
    s.execute("export.queue.add", plain.clone()).unwrap();
    assert_eq!(cancelled(&mut s, shot), "Shot_2.wav", "premise");
    assert_eq!(last(&s.execute("export.queue.add", plain).unwrap()), "Shot_3.wav");
    assert_eq!(cancelled(&mut s, version), "Take_r1.wav", "premise");
    let take = s.execute("export.queue.add", json!({"path": dir.path("Take.wav"), "format": "wav", "versionNumber": true})).unwrap();
    assert_eq!(last(&take), "Take_r2.wav");
}

/// A name freed by taking its item off the queue, and given out again, was taken since for an item queued before.
#[test]
fn a_retry_does_not_take_back_a_name_freed_and_given_out_again() {
    let mut s = demo();
    let dir = Scratch::new("version-retry-freed");
    let add = |s: &mut Session, number: serde_json::Value| {
        s.execute("export.queue.add", wav(dir.path("clip.wav"), json!({"versionNumber": number}))).unwrap();
        queue(s).pop().unwrap()["id"].as_u64().unwrap()
    };
    let automatic = add(&mut s, json!(true));
    s.execute("export.queue.cancel", json!({"id": automatic})).unwrap();
    let typed = add(&mut s, json!(1));
    s.execute("export.queue.cancel", json!({"id": typed})).unwrap();
    s.execute("export.queue.remove", json!({"id": automatic})).unwrap();
    let out = s.execute("file.exportMedia", wav(dir.path("clip.wav"), json!({"versionNumber": true, "wait": true}))).unwrap();
    let finished = std::fs::read(out["path"].as_str().unwrap()).unwrap();
    let e = s.execute("export.queue.retry", json!({"id": typed, "start": true, "wait": true})).unwrap_err().to_string();
    assert!(e.contains("clip_r1.wav is taken since"), "{e}");
    assert_eq!(std::fs::read(out["path"].as_str().unwrap()).unwrap(), finished);
}
