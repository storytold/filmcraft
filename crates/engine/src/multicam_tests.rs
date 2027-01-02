//! Synchronisation and multi-camera editing end to end.
//!
//! Fixtures (ffmpeg, `target/fixtures/multicam/`): one "event" (pink noise gated into bursts, so
//! it is not periodic) recorded by three devices that started at different times — two cameras
//! (MJPEG + PCM `.mov` with QuickTime timecode) and an external recorder (`.wav`) — each with its
//! own gain and independent noise. The true offsets are known to the sample.
//!
//! The editing tests use movies made with our own encoders (no ffmpeg).

use std::path::{Path, PathBuf};
use std::process::Command;

use filmcraft_media::DemoScene;
use filmcraft_project::{ClipId, ItemId, Marker, MarkerId, MarkerKind, MulticamAudio, Sequence, TrackItem};
use filmcraft_time::{FrameRate, TICKS_PER_SECOND, Tick};
use serde_json::{Value, json};

use crate::Session;
use crate::media_test_util::{make_movie, psnr, tmp_dir};

const SR: i64 = 48_000;
/// Event samples at which each recording starts (camera A, camera B, recorder).
const START_A: i64 = 96_000;
const START_B: i64 = 96_000 + 121_234;
const START_REC: i64 = 48_000;
const SAMPLE: Tick = Tick(TICKS_PER_SECOND / SR);

fn ff(ffmpeg: &Path, args: &[&str]) -> bool {
    Command::new(ffmpeg).args(["-v", "error", "-y"]).args(args).status().map(|s| s.success()).unwrap_or(false)
}

/// The event as heard by one device: starts at event sample `start`, `secs` long, `gain`, white
/// noise of amplitude `noise` (seed `seed`).
fn mic_filter(start: i64, secs: f64, gain: f64, noise: f64, seed: u32) -> String {
    let len = (secs * SR as f64) as i64;
    format!(
        "anoisesrc=d=60:c=pink:r=48000:a=0.35:s=7,volume='if(lt(mod(t*2.7\\,1)\\,0.55)\\,1\\,0.08)':eval=frame,atrim=start_sample={start},asetpts=N/SR/TB,volume={gain}[s];\
         anoisesrc=d=60:c=white:r=48000:a={noise}:s={seed}[n];[s][n]amix=inputs=2:normalize=0:duration=first,atrim=end_sample={len}[a]"
    )
}

/// (camera A .mov, camera B .mov, recorder .wav), or None without ffmpeg.
fn fixtures() -> Option<(PathBuf, PathBuf, PathBuf)> {
    let ffmpeg = filmcraft_testkit::ffmpeg_or_skip("multicam fixtures")?;
    let dir = filmcraft_testkit::fixtures_dir("multicam");
    let cam = |name: &str, src: &str, start: i64, secs: f64, gain: f64, noise: f64, seed: u32, tc: &str| {
        filmcraft_testkit::fixtures::generate(&dir.join(name), |tmp| {
            let t = tmp.to_string_lossy();
            let video = format!("{src}=s=320x180:r=24:d={secs}");
            ff(
                &ffmpeg,
                &[
                    "-f",
                    "lavfi",
                    "-i",
                    &video,
                    "-filter_complex",
                    &mic_filter(start, secs, gain, noise, seed),
                    "-map",
                    "0:v",
                    "-map",
                    "[a]",
                    "-c:v",
                    "mjpeg",
                    "-q:v",
                    "8",
                    "-c:a",
                    "pcm_s16le",
                    "-ar",
                    "48000",
                    "-ac",
                    "1",
                    "-timecode",
                    tc,
                    "-shortest",
                    &t,
                ],
            )
        })
    };
    let a = cam("camA.mov", "testsrc2", START_A, 12.0, 1.0, 0.02, 11, "01:00:00:00")?;
    let b = cam("camB.mov", "smptebars", START_B, 10.0, 0.25, 0.05, 12, "01:00:02:12")?;
    let rec = filmcraft_testkit::fixtures::generate(&dir.join("recorder.wav"), |tmp| {
        let t = tmp.to_string_lossy();
        ff(
            &ffmpeg,
            &[
                "-f",
                "lavfi",
                "-i",
                "anullsrc=r=48000",
                "-filter_complex",
                &mic_filter(START_REC, 16.0, 1.5, 0.003, 13),
                "-map",
                "[a]",
                "-c:a",
                "pcm_s16le",
                "-ac",
                "1",
                &t,
            ],
        )
    })?;
    Some((a, b, rec))
}

fn import(s: &mut Session, files: &[&Path]) -> Vec<ItemId> {
    let paths: Vec<String> = files.iter().map(|p| p.to_string_lossy().into_owned()).collect();
    let r = s.execute("file.import", json!({"paths": paths})).unwrap();
    r["items"].as_array().unwrap().iter().map(|v| ItemId(v.as_u64().unwrap())).collect()
}

fn ids(v: &[ItemId]) -> Value {
    json!(v.iter().map(|i| i.0).collect::<Vec<_>>())
}

/// Run a Project-panel command on `items` (selected first, as in the UI).
fn on_items(s: &mut Session, cmd: &str, items: &[ItemId], mut p: Value) -> crate::Result<Value> {
    s.execute("project.select", json!({"items": ids(items)})).unwrap();
    p["items"] = ids(items);
    s.execute(cmd, p)
}

/// Timeline time at which event sample `m` plays in clip `ti` (whose media starts at event sample
/// `start`).
fn event_time(ti: &TrackItem, start: i64, m: i64) -> Tick {
    let media = Tick::from_units(m - start, SR);
    ti.start + (media - ti.source_in)
}

fn find_clip(q: &Sequence, item: ItemId, video: bool) -> &TrackItem {
    let tracks = if video { &q.video_tracks } else { &q.audio_tracks };
    tracks.iter().flat_map(|t| t.items.iter()).find(|i| i.item == item).unwrap_or_else(|| panic!("no clip of {item:?}"))
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn audio_multicam_can_finish_in_the_background_or_cancel_without_an_edit() {
    use std::sync::atomic::Ordering;
    let Some((a, b, _)) = fixtures() else { return };
    let mut s = Session::default();
    let items = import(&mut s, &[&a, &b]);
    let before = s.project.clone();
    let mut transcript = filmcraft_project::Transcript { language: "en".into(), ..Default::default() };
    transcript.words.push(filmcraft_project::Word::new("hello", Tick::ZERO, Tick::from_units(1, 4)));
    s.transcriber =
        Some(std::sync::Arc::new(craft_asr::transcribe::FixedTranscriber { transcript: crate::transcript::to_asr(transcript), id: "fixed".into() }));
    s.prefs.media_analysis.auto_transcribe = true;
    for (cancel, replaced) in [(true, false), (false, true), (false, false)] {
        let answer = on_items(&mut s, "clip.createMulticam", &items, json!({"method":"audio", "wait":false})).unwrap();
        let job = s.jobs.iter().find(|j| Some(j.id) == answer["job"].as_u64()).unwrap().clone();
        assert_eq!(s.project, before, "the dialog can return before creating the sequence");
        if replaced {
            s.document_epoch += 1;
        }
        s.state.project_selection.clear();
        wait_for_sync_answer(&s);
        if cancel {
            // Cancellation wins even when the answer is ready but has not been applied.
            s.execute("jobs.cancel", json!({"job":job.id})).unwrap();
        }
        if replaced {
            s.poll_persistence();
        } else {
            // A headless session has no UI frame to collect the result.
            let jobs = s.execute("jobs.list", json!({})).unwrap();
            assert_eq!(jobs.as_array().unwrap().iter().find(|j| j["id"] == job.id).unwrap()["finished"], true);
        }
        assert!(job.progress.finished.load(Ordering::Acquire));
        if cancel || replaced {
            assert!(job.progress.error.lock().unwrap().is_some());
            assert_eq!(s.project, before);
        } else {
            assert_eq!(job.progress.done.load(Ordering::Relaxed), job.progress.total.load(Ordering::Relaxed));
            let q = s.project.sequence(s.state.project_selection[0]).unwrap();
            assert_eq!(q.multicam.as_ref().unwrap().cameras.len(), 2);
            assert!(items.iter().all(|id| s.project.transcripts.contains_key(id)));
            let created = s.project.clone();
            s.undo().unwrap();
            assert_eq!(s.project, before);
            s.redo().unwrap();
            assert_eq!(s.project, created);
        }
    }
}

fn wait_for_sync_answer(s: &Session) {
    let start = std::time::Instant::now();
    while !s.multicam_sync.as_ref().unwrap().answer_ready() {
        assert!(start.elapsed().as_secs() < 90);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[test]
fn audio_multicam_waits_until_dynamic_trim_releases_its_snapshot() {
    let Some((a, b, _)) = fixtures() else { return };
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let items = import(&mut s, &[&a, &b]);
    let clip = s.active_sequence().unwrap().video_tracks[0].items[0].id;
    s.execute("trim.selectEditPoint", json!({"clip":clip.0,"edge":"out","kind":"roll"})).unwrap();
    let before = s.project.clone();
    let answer = on_items(&mut s, "clip.createMulticam", &items, json!({"method":"audio", "wait":false})).unwrap();
    let job = s.jobs.iter().find(|j| Some(j.id) == answer["job"].as_u64()).unwrap().clone();
    // Start a zero-offset trim before the first poll, even on a fast worker.
    crate::trim::shuttle(&mut s, &json!({"direction":"forward","clock":10.0})).unwrap();
    wait_for_sync_answer(&s);
    s.poll_persistence();
    assert!(!job.progress.finished.load(std::sync::atomic::Ordering::Acquire));
    assert_eq!(s.project, before);
    s.execute("trim.cancelDynamic", json!({})).unwrap();
    s.poll_persistence();
    assert!(job.progress.finished.load(std::sync::atomic::Ordering::Acquire));
    assert!(s.project.sequence(s.state.project_selection[0]).unwrap().multicam.is_some());
    s.undo().unwrap();
    assert_eq!(s.project, before);
}

#[test]
fn audio_multicam_finishes_with_a_visible_transcription_warning() {
    let Some((a, b, _)) = fixtures() else { return };
    let mut s = Session::default();
    let items = import(&mut s, &[&a, &b]);
    s.prefs.media_analysis.auto_transcribe = true;
    s.prefs.media_analysis.whisper_model = "missing-test-model".into();
    let answer = on_items(&mut s, "clip.createMulticam", &items, json!({"method":"audio", "wait":false})).unwrap();
    wait_for_sync_answer(&s);
    s.drain_events();
    s.poll_persistence();
    let job = s.jobs.iter().find(|j| Some(j.id) == answer["job"].as_u64()).unwrap();
    assert!(s.project.sequence(s.state.project_selection[0]).unwrap().multicam.is_some());
    let last = s
        .events
        .iter()
        .rev()
        .find_map(|e| match e {
            crate::Event::Toast { message, error } => Some((message, *error)),
            _ => None,
        })
        .unwrap();
    assert!(last.1 && last.0.contains("missing-test-model"), "{last:?}");
    assert_eq!(&*job.progress.status.lock().unwrap(), last.0);
}

#[test]
fn audio_multicam_recognition_runs_in_the_cancellable_sync_job() {
    use std::sync::atomic::{AtomicBool, Ordering};
    struct Held(std::sync::Arc<AtomicBool>);
    impl craft_asr::transcribe::Transcriber for Held {
        fn id(&self) -> String {
            "held".into()
        }
        fn transcribe(
            &self,
            _: &[f32],
            _: &craft_asr::transcribe::Options,
            progress: craft_asr::transcribe::ProgressFn,
        ) -> std::result::Result<craft_asr::transcribe::Transcript, craft_asr::transcribe::SpeechError> {
            let start = std::time::Instant::now();
            while start.elapsed().as_secs() < 30 && progress(0.5, "Waiting") {
                self.0.store(true, Ordering::Release);
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            Err(craft_asr::transcribe::SpeechError::Cancelled)
        }
    }
    let Some((a, b, _)) = fixtures() else { return };
    let mut s = Session::default();
    let items = import(&mut s, &[&a, &b]);
    let before = s.project.clone();
    let recognizing = std::sync::Arc::new(AtomicBool::new(false));
    s.transcriber = Some(std::sync::Arc::new(Held(recognizing.clone())));
    s.prefs.media_analysis.auto_transcribe = true;
    let answer = on_items(&mut s, "clip.createMulticam", &items, json!({"method":"audio", "wait":false})).unwrap();
    let job = s.jobs.iter().find(|j| Some(j.id) == answer["job"].as_u64()).unwrap().clone();
    let start = std::time::Instant::now();
    while !recognizing.load(Ordering::Acquire) {
        assert!(!s.multicam_sync.as_ref().unwrap().answer_ready(), "recognition must run before the worker returns");
        assert!(start.elapsed().as_secs() < 90);
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert!(job.progress.status.lock().unwrap().contains("Waiting"));
    let progress = job.progress.done.load(Ordering::Relaxed);
    assert!(progress > 0 && progress < job.progress.total.load(Ordering::Relaxed));
    s.execute("jobs.list", json!({})).unwrap();
    let error = s.execute("transcript.generate", json!({"items":ids(&items),"wait":false})).unwrap_err();
    assert!(error.to_string().contains("multi-camera sync"), "{error}");
    assert_eq!(s.project, before);
    s.execute("jobs.cancel", json!({"job": job.id})).unwrap();
    let start = std::time::Instant::now();
    while !s.multicam_sync.as_ref().unwrap().answer_ready() {
        assert!(start.elapsed().as_secs() < 10, "the recognizer must see Cancel");
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    s.poll_persistence();
    assert!(job.progress.error.lock().unwrap().is_some());
    assert_eq!(s.project, before);
}

#[test]
fn background_camera_sync_preserves_new_selection_on_window_poll() {
    let Some((a, b, rec)) = fixtures() else { return };
    let mut s = Session::default();
    let items = import(&mut s, &[&a, &b, &rec]);
    on_items(&mut s, "clip.createMulticam", &items[..2], json!({"method":"audio","wait":false})).unwrap();
    s.state.project_selection = vec![items[2]];
    wait_for_sync_answer(&s);
    s.poll_persistence();
    assert_eq!(s.state.project_selection, [items[2]]);
    s.execute("project.delete", json!({})).unwrap();
    assert!(s.project.item(items[2]).is_none());
    assert!(s.project.items.keys().any(|id| s.project.sequence(*id).is_some_and(|q| q.multicam.is_some())));
}

#[test]
fn background_camera_sync_checks_recordings_instead_of_project_identity() {
    let Some((a, b, _)) = fixtures() else { return };
    let mut s = Session::default();
    let items = import(&mut s, &[&a, &b]);
    let start = |s: &mut Session| on_items(s, "clip.createMulticam", &items, json!({"method":"audio","wait":false})).unwrap();
    start(&mut s);
    s.media_revisions.insert(items[0], 1);
    wait_for_sync_answer(&s);
    s.poll_persistence();
    assert!(s.jobs.last().unwrap().progress.error.lock().unwrap().is_some());
    start(&mut s);
    // Naming an untitled project on its first save must not throw away the analysis.
    std::sync::Arc::make_mut(&mut s.project).name = "Interview".into();
    wait_for_sync_answer(&s);
    s.poll_persistence();
    assert_eq!(s.project.name, "Interview");
    assert!(s.jobs.last().unwrap().progress.error.lock().unwrap().is_none());
    assert!(s.project.sequence(s.state.project_selection[0]).unwrap().multicam.is_some());
}

#[test]
fn background_camera_sync_notices_a_file_linked_again_under_its_own_name() {
    let Some((a, _, _)) = fixtures() else { return };
    let mut s = Session::default();
    let wav = tmp_dir("multicam-same-name").join("b.wav");
    let write = |seed| std::fs::write(&wav, filmcraft_media::wav::write_wav16(&noise(5 * SR as usize, seed), 1, SR as u32)).unwrap();
    write(1);
    let items = import(&mut s, &[&a, &wav]);
    on_items(&mut s, "clip.createMulticam", &items, json!({"method":"audio","wait":false})).unwrap();
    wait_for_sync_answer(&s);
    write(2);
    // not through `execute`, which would collect the finished sync first
    crate::relink::relink(&mut s, &json!({"item":items[1].0,"path":wav,"force":true})).unwrap();
    s.poll_persistence();
    assert!(s.jobs.last().unwrap().progress.error.lock().unwrap().is_some());
}

#[test]
fn background_camera_sync_stops_when_the_document_changes() {
    let Some((a, b, _)) = fixtures() else { return };
    let mut s = Session::default();
    let items = import(&mut s, &[&a, &b]);
    on_items(&mut s, "clip.createMulticam", &items, json!({"method":"audio","wait":false})).unwrap();
    s.begin_document();
    assert!(s.multicam_sync.is_none());
    let job = s.jobs.last().unwrap();
    assert!(job.progress.cancel.load(std::sync::atomic::Ordering::Acquire));
    assert!(job.progress.finished.load(std::sync::atomic::Ordering::Acquire));
}

#[test]
fn background_camera_sync_reports_a_poor_match_in_the_job_and_window() {
    let Some((a, _, _)) = fixtures() else { return };
    let mut s = Session::default();
    let dir = tmp_dir("multicam-bad-match");
    let music = dir.join("music.wav");
    std::fs::write(&music, filmcraft_media::wav::write_wav16(&noise(5 * SR as usize, 99), 1, SR as u32)).unwrap();
    let items = import(&mut s, &[&a, &music]);
    let started = on_items(&mut s, "clip.createMulticam", &items, json!({"method":"audio","wait":false})).unwrap();
    wait_for_sync_answer(&s);
    s.poll_persistence();
    let jobs = s.execute("jobs.list", json!({})).unwrap();
    let job = jobs.as_array().unwrap().iter().find(|j| j["id"] == started["job"]).unwrap();
    assert_eq!(job["multicam"]["sequence"], s.state.project_selection[0].0);
    assert_eq!(job["multicam"]["clips"][1]["audio"]["reliable"], false);
    assert!(s.jobs.last().unwrap().progress.status.lock().unwrap().contains("unreliable"));
}

#[test]
fn audio_multicam_completion_preserves_the_next_commands_selection() {
    let Some((a, b, rec)) = fixtures() else { return };
    let mut s = Session::default();
    let items = import(&mut s, &[&a, &b, &rec]);
    let before = s.project.clone();
    on_items(&mut s, "clip.createMulticam", &items[..2], json!({"method":"audio","wait":false})).unwrap();
    s.state.project_selection = vec![items[2]];
    wait_for_sync_answer(&s);
    // The implicit target is the recorder, even when this command collects a ready sync.
    s.execute("project.delete", json!({})).unwrap();
    assert!(s.project.item(items[2]).is_none());
    assert!(s.project.items.keys().any(|id| s.project.sequence(*id).is_some_and(|q| q.multicam.is_some())));
    assert!(s.project.transcripts.is_empty());
    s.undo().unwrap();
    assert!(s.project.item(items[2]).is_some());
    s.undo().unwrap();
    assert_eq!(s.project, before);
}

#[test]
fn audio_sync_multicam_sample_accurate() {
    let Some((a, b, rec)) = fixtures() else { return };
    let mut s = Session::default();
    let items = import(&mut s, &[&a, &b, &rec]);
    let t0 = std::time::Instant::now();
    let r =
        on_items(&mut s, "clip.createMulticam", &items, json!({"method": "audio", "audio": "switch", "name": "Interview MC", "processedBin": true})).unwrap();
    let ms = t0.elapsed().as_secs_f64() * 1000.0;
    let seq_id = ItemId(r["sequence"].as_u64().unwrap());
    let q = s.project.sequence(seq_id).unwrap().clone();
    // structure: two cameras with video, an audio-only recorder, switching audio
    let mc = q.multicam.as_ref().unwrap();
    assert_eq!(mc.cameras.len(), 3);
    assert_eq!(q.video_tracks.len(), 2);
    assert_eq!(q.audio_tracks.len(), 3);
    assert_eq!(mc.audio, MulticamAudio::SwitchAudio);
    assert_eq!(mc.cameras[0].name, "camA.mov");
    assert!(mc.cameras[2].video_track.is_none() && mc.cameras[2].audio_tracks.len() == 1, "the recorder is an audio-only source");
    assert_eq!(q.video_tracks[0].name, "camA.mov");
    assert_eq!(s.project.item(seq_id).unwrap().type_label(), "Multi-Camera Source Sequence");
    // processed clips moved into their bin
    let bin = s.project.root.children.iter().find_map(|c| match c {
        filmcraft_project::BinEntry::Bin(b) if b.name == "Processed Clips" => Some(b.clone()),
        _ => None,
    });
    assert_eq!(bin.map(|b| b.children.len()), Some(3));
    // every recording plays event sample m at the same timeline time (±1 sample)
    let clips = [(find_clip(&q, items[0], false), START_A), (find_clip(&q, items[1], false), START_B), (find_clip(&q, items[2], false), START_REC)];
    let m = 300_000;
    let t_ref = event_time(clips[0].0, clips[0].1, m);
    let mut worst = Tick::ZERO;
    for (c, start) in &clips[1..] {
        let d = (event_time(c, *start, m) - t_ref).abs();
        worst = worst.max(d);
    }
    // video clips sit on frame boundaries and keep the same alignment as their audio
    for (k, item) in items[..2].iter().enumerate() {
        let v = find_clip(&q, *item, true);
        assert_eq!(v.start, q.settings.frame_rate.snap(v.start), "frame-aligned");
        assert_eq!((v.start, v.source_in), (clips[k].0.start, clips[k].0.source_in));
    }
    let report = &r["clips"];
    eprintln!(
        "audio sync: worst error {:.2} samples over 3 recordings; B lag {} (truth {}), recorder lag {} (truth {}); {ms:.0} ms",
        worst.0 as f64 / SAMPLE.0 as f64,
        report[1]["audio"]["lagSamples"],
        START_B - START_A,
        report[2]["audio"]["lagSamples"],
        START_REC - START_A
    );
    assert!(worst <= SAMPLE, "worst {} samples", worst.0 as f64 / SAMPLE.0 as f64);
    assert!(report[1]["audio"]["reliable"].as_bool().unwrap() && report[2]["audio"]["reliable"].as_bool().unwrap(), "{report}");
    // undo removes the sequence and restores the bins
    s.execute("edit.undo", json!({})).unwrap();
    assert!(s.project.sequence(seq_id).is_none());
}

#[test]
fn timecode_marker_and_in_point_sync_within_one_frame() {
    let Some((a, b, _)) = fixtures() else { return };
    let mut s = Session::default();
    let items = import(&mut s, &[&a, &b]);
    let truth = Tick::from_units(START_B - START_A, SR);
    let rate = FrameRate::FPS_24;
    let offset_of = |s: &Session, r: &Value| -> Tick {
        let q = s.project.sequence(ItemId(r["sequence"].as_u64().unwrap())).unwrap();
        let (va, vb) = (find_clip(q, items[0], true), find_clip(q, items[1], true));
        // timeline time of media 0 of each camera; B starts `truth` after A in the event
        (vb.start - vb.source_in) - (va.start - va.source_in)
    };
    // timecode: A 01:00:00:00, B 01:00:02:12 = 2.5 s later (the true offset is 2.5257 s)
    let r = on_items(&mut s, "clip.createMulticam", &items, json!({"method": "timecode"})).unwrap();
    let off = offset_of(&s, &r);
    assert_eq!(off, rate.tick_of(60), "timecode offset is exactly 60 frames");
    assert!((off - truth).abs() <= rate.frame_duration(), "within a frame of the truth");
    // ignoring hours gives the same result here
    let r = on_items(&mut s, "clip.createMulticam", &items, json!({"method": "timecode", "ignoreHours": true})).unwrap();
    assert_eq!(offset_of(&s, &r), rate.tick_of(60));
    // clip markers: the same event moment marked in both clips (frame accuracy)
    let event_frame_a = 72; // 3 s into camera A
    let at_b = rate.tick_of(event_frame_a) - truth;
    let mut p = (*s.project).clone();
    for (it, t) in [(items[0], rate.tick_of(event_frame_a)), (items[1], rate.snap(at_b))] {
        let m = p.item_mut(it).unwrap().as_media_mut().unwrap();
        m.markers.push(Marker {
            url: String::new(),
            author: String::new(),
            custom_color: None,
            id: MarkerId(900 + it.0),
            start: t,
            duration: Tick::ZERO,
            name: "clap".into(),
            comment: String::new(),
            kind: MarkerKind::Comment,
            color: filmcraft_project::Label::Rose,
        });
    }
    s.project = std::sync::Arc::new(p);
    let r = on_items(&mut s, "clip.createMulticam", &items, json!({"method": "marker", "marker": "clap"})).unwrap();
    let off = offset_of(&s, &r);
    assert!((off - truth).abs() <= rate.frame_duration(), "marker sync {} vs {}", off.0, truth.0);
    // In points: A's In at 2.5 s, B's at 0 → B starts 2.5 s after A
    let mut p = (*s.project).clone();
    p.item_mut(items[0]).unwrap().as_media_mut().unwrap().mark_in = Some(rate.tick_of(60));
    s.project = std::sync::Arc::new(p);
    let r = on_items(&mut s, "clip.createMulticam", &items, json!({"method": "in"})).unwrap();
    assert_eq!(offset_of(&s, &r), rate.tick_of(60));
    // Out points: A ends at 12 s, B at 10 s, both Outs unset → ends aligned: B media 0 at 2 s
    let r = on_items(&mut s, "clip.createMulticam", &items, json!({"method": "out"})).unwrap();
    assert_eq!(offset_of(&s, &r), rate.tick_of(48));
    // a missing marker is an error, not a guess
    assert!(on_items(&mut s, "clip.createMulticam", &items, json!({"method": "marker", "marker": "nope"})).is_err());
}

#[test]
fn merge_clips_by_audio() {
    let Some((a, _, rec)) = fixtures() else { return };
    let mut s = Session::default();
    let items = import(&mut s, &[&a, &rec]);
    let r = on_items(&mut s, "clip.mergeClips", &items, json!({"method": "audio", "removeVideoAudio": true})).unwrap();
    let id = ItemId(r["item"].as_u64().unwrap());
    let q = s.project.sequence(id).unwrap();
    assert_eq!(s.project.item(id).unwrap().type_label(), "Merged Clip");
    assert_eq!(s.project.item(id).unwrap().name, "camA.mov - Merged");
    assert_eq!((q.video_tracks.len(), q.audio_tracks.len()), (1, 1), "camera audio removed");
    let v = find_clip(q, items[0], true);
    let ar = find_clip(q, items[1], false);
    assert_eq!(v.link, ar.link, "merged parts are linked");
    // the recorder's event sample m plays with the camera's
    let m = 400_000;
    let d = (event_time(ar, START_REC, m) - (v.start + (Tick::from_units(m - START_A, SR) - v.source_in))).abs();
    assert!(d <= SAMPLE, "merge offset error {} samples", d.0 as f64 / SAMPLE.0 as f64);
    assert!(on_items(&mut s, "clip.mergeClips", &items[..1], json!({})).is_err(), "needs audio clips");
}

#[test]
fn timeline_synchronize_by_audio_and_timecode() {
    let Some((a, b, rec)) = fixtures() else { return };
    let mut s = Session::default();
    let items = import(&mut s, &[&a, &b, &rec]);
    let mut p = (*s.project).clone();
    let rate = FrameRate::FPS_24;
    let seq = p.new_sequence("Edit", filmcraft_project::SequenceSettings { width: 320, height: 180, frame_rate: rate, ..Default::default() }, 2, 3, None);
    // camera B on V2/A2 at 20 s, recorder on A3 at 1 s, camera A on V1/A1 at 5 s
    let place = |p: &mut filmcraft_project::Project, it: ItemId, at: i64, v: Option<usize>, a: usize| {
        let d = p.item(it).unwrap().duration();
        let range = filmcraft_time::TimeRange::new(Tick::ZERO, d);
        let link = p.alloc_id();
        if let Some(vt) = v {
            let mut vi = p.make_track_item(it, filmcraft_project::TrackKind::Video, rate.tick_of(at), range, rate).unwrap();
            vi.link = Some(link);
            p.sequence_mut(seq).unwrap().video_tracks[vt].items.push(vi);
        }
        let mut ai = p.make_track_item(it, filmcraft_project::TrackKind::Audio, rate.tick_of(at), range, rate).unwrap();
        ai.link = Some(link);
        p.sequence_mut(seq).unwrap().audio_tracks[a].items.push(ai);
    };
    place(&mut p, items[0], 120, Some(0), 0);
    place(&mut p, items[1], 480, Some(1), 1);
    place(&mut p, items[2], 24, None, 2);
    s.project = std::sync::Arc::new(p);
    s.state.active_sequence = Some(seq);
    let all: Vec<u64> = s.project.sequence(seq).unwrap().all_tracks().flat_map(|t| t.items.iter().map(|i| i.id.0)).collect();
    s.execute("timeline.select", json!({"clips": all})).unwrap();
    let r = s.execute("clip.synchronize", json!({"method": "audio"})).unwrap();
    assert_eq!(r["moved"], 2, "{r}");
    let q = s.active_sequence().unwrap().clone();
    let ca = find_clip(&q, items[0], false);
    assert_eq!(ca.start, rate.tick_of(120), "the reference (V1) stays put");
    let m = 350_000;
    for (it, start) in [(items[1], START_B), (items[2], START_REC)] {
        let c = find_clip(&q, it, false);
        let d = (event_time(c, start, m) - event_time(ca, START_A, m)).abs();
        assert!(d <= SAMPLE, "timeline sync error {} samples", d.0 as f64 / SAMPLE.0 as f64);
        assert_eq!(c.start, rate.snap(c.start), "moved clips stay on frames");
    }
    let vb = find_clip(&q, items[1], true);
    let ab = find_clip(&q, items[1], false);
    assert_eq!((vb.start, vb.source_in), (ab.start, ab.source_in), "linked partners moved together");
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(find_clip(s.active_sequence().unwrap(), items[1], false).start, rate.tick_of(480));
    // timecode: B lands exactly 60 frames after A
    s.execute("timeline.select", json!({"clips": all})).unwrap();
    let r = s.execute("clip.synchronize", json!({"method": "timecode", "track": "V1"})).unwrap();
    assert!(r["moved"].as_u64().unwrap() >= 1);
    let q = s.active_sequence().unwrap();
    assert_eq!(find_clip(q, items[1], true).start - find_clip(q, items[0], true).start, rate.tick_of(60));
}

/// Where the camera's recording starts in the recorder's, in samples: not on a 24 fps frame.
const CAM_IN_REC: usize = 73_234;

/// White noise from a fixed seed, `n` samples.
fn noise(n: usize, seed: u64) -> Vec<f32> {
    let mut x = seed;
    (0..n)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            ((x >> 40) as f32 / (1u64 << 24) as f32 - 0.5) * 0.6
        })
        .collect()
}

/// A recorder (10 s), a camera that heard the same thing from [`CAM_IN_REC`] on (5 s) and a piece
/// of music that has nothing to do with them (5 s), as WAVs on A1, A2 and A3 of a 24 fps sequence
/// at frames 0, 48 and 72, all selected. Returns (session, [recorder, camera, music] items).
fn recorder_camera_and_music() -> (Session, [ItemId; 3]) {
    recorder_camera_and_music_at([(0, 0), (1, 48), (2, 72)])
}

/// [`recorder_camera_and_music`] with each clip at its own (audio track index, frame).
fn recorder_camera_and_music_at(at: [(usize, i64); 3]) -> (Session, [ItemId; 3]) {
    let dir = tmp_dir("sync-reliable");
    let rec = noise(10 * SR as usize, 7);
    let cam = rec[CAM_IN_REC..CAM_IN_REC + 5 * SR as usize].to_vec();
    let music = noise(5 * SR as usize, 99);
    let mut paths = Vec::new();
    for (name, samples) in [("rec.wav", &rec), ("cam.wav", &cam), ("music.wav", &music)] {
        let path = dir.join(name);
        std::fs::write(&path, filmcraft_media::wav::write_wav16(samples, 1, SR as u32)).unwrap();
        paths.push(path);
    }
    let mut s = Session::default();
    let refs: Vec<&Path> = paths.iter().map(PathBuf::as_path).collect();
    let items = import(&mut s, &refs);
    let mut p = (*s.project).clone();
    let rate = FrameRate::FPS_24;
    let seq = p.new_sequence("Sync", filmcraft_project::SequenceSettings { frame_rate: rate, ..Default::default() }, 1, 3, None);
    for (it, (track, frame)) in items.iter().zip(at) {
        let range = filmcraft_time::TimeRange::new(Tick::ZERO, p.item(*it).unwrap().duration());
        let clip = p.make_track_item(*it, filmcraft_project::TrackKind::Audio, rate.tick_of(frame), range, rate).unwrap();
        p.sequence_mut(seq).unwrap().audio_tracks[track].items.push(clip);
    }
    s.project = std::sync::Arc::new(p);
    s.state.active_sequence = Some(seq);
    let all: Vec<u64> = s.project.sequence(seq).unwrap().all_tracks().flat_map(|t| t.items.iter().map(|i| i.id.0)).collect();
    s.execute("timeline.select", json!({"clips": all})).unwrap();
    (s, [items[0], items[1], items[2]])
}

/// A clip whose audio match is not reliable stays where it is and is reported, instead of moving
/// by whatever lag the correlation peaked at; `moveUnreliable` still moves it.
#[test]
fn synchronize_leaves_a_clip_without_a_reliable_audio_match_where_it_is() {
    let (mut s, [rec, cam, music]) = recorder_camera_and_music();
    let music_clip = find_clip(s.active_sequence().unwrap(), music, false).clone();
    let r = s.execute("clip.synchronize", json!({"method": "audio", "track": "A1"})).unwrap();
    let row = |item: ItemId| r["clips"].as_array().unwrap().iter().find(|c| c["item"] == item.0).unwrap().clone();
    assert_eq!(row(cam)["audio"]["reliable"], true, "{r}");
    assert_eq!(row(music)["audio"]["reliable"], false, "{r}");
    assert_eq!(r["moved"], 1, "only the camera moves: {r}");
    assert_eq!(r["skipped"], json!([music_clip.id.0]), "{r}");
    let q = s.active_sequence().unwrap();
    assert_eq!(find_clip(q, music, false), &music_clip, "the music stays where it was");
    let (c, rc) = (find_clip(q, cam, false), find_clip(q, rec, false));
    assert_eq!(c.start - c.source_in, rc.start + Tick::from_units(CAM_IN_REC as i64, SR), "the camera is in sync");
    s.execute("edit.undo", json!({})).unwrap();
    let all: Vec<u64> = s.active_sequence().unwrap().all_tracks().flat_map(|t| t.items.iter().map(|i| i.id.0)).collect();
    s.execute("timeline.select", json!({"clips": all})).unwrap();
    let r = s.execute("clip.synchronize", json!({"method": "audio", "track": "A1", "moveUnreliable": true})).unwrap();
    assert!(r["moved"].as_u64() >= Some(2) && r["skipped"] == json!([]), "{r}");
    assert_ne!(find_clip(s.active_sequence().unwrap(), music, false).start, music_clip.start, "moved when asked to");
}

/// The result says where each clip starts once synchronized: a clip whose sync point falls between
/// frames starts on the next frame, with its source In trimmed by the rest, and the result gives
/// that frame, not the one before it.
#[test]
fn synchronize_reports_where_each_clip_lands() {
    let (mut s, [_, cam, _]) = recorder_camera_and_music();
    let r = s.execute("clip.synchronize", json!({"method": "audio", "track": "A1"})).unwrap();
    let rate = FrameRate::FPS_24;
    let q = s.active_sequence().unwrap();
    assert!(find_clip(q, cam, false).source_in > Tick::ZERO, "the sync point falls between frames");
    for row in r["clips"].as_array().unwrap() {
        let clip = find_clip(q, ItemId(row["item"].as_u64().unwrap()), false);
        assert_eq!((row["start"].as_i64(), row["startFrame"].as_i64()), (Some(clip.start.0), Some(rate.frame_at(clip.start))), "{row}");
    }
}

/// A clip left in place stays whole: when a clip that moves would land on it on the same track,
/// Synchronize refuses, names it, and changes nothing (no edit, no undo step).
#[test]
fn synchronize_refuses_to_move_a_clip_onto_one_it_leaves_in_place() {
    // the camera at frame 0 and the music right after it on A2; synced, the camera would cover it
    let (mut s, [_, cam, music]) = recorder_camera_and_music_at([(0, 0), (1, 0), (1, 120)]);
    let before = s.project.clone();
    let undo = s.history.undo.len();
    let music_before = find_clip(s.active_sequence().unwrap(), music, false).clone();
    let r = s.execute("clip.synchronize", json!({"method": "audio", "track": "A1"}));
    let q = s.active_sequence().unwrap();
    let (music_clip, cam_clip) = (find_clip(q, music, false), find_clip(q, cam, false));
    let err = match r {
        Ok(r) => panic!(
            "synchronized anyway, skipped {}: the music went from start frame {} ({} frames) to start frame {} ({} frames)",
            r["skipped"],
            FrameRate::FPS_24.frame_at(music_before.start),
            FrameRate::FPS_24.frame_at(music_before.duration),
            FrameRate::FPS_24.frame_at(music_clip.start),
            FrameRate::FPS_24.frame_at(music_clip.duration)
        ),
        Err(e) => e.to_string(),
    };
    assert!(err.contains(&music_clip.name) && err.contains(&format!("clip {}", music_clip.id.0)), "names the clip left in place: {err}");
    assert!(err.contains(&format!("clip {}", cam_clip.id.0)), "and the one that would move onto it: {err}");
    assert!(*s.project == *before, "nothing changed");
    assert_eq!(s.history.undo.len(), undo, "no undo step");
    // with `moveUnreliable` nothing is left in place, so nothing is refused
    let r = s.execute("clip.synchronize", json!({"method": "audio", "track": "A1", "moveUnreliable": true})).unwrap();
    assert_eq!(r["skipped"], json!([]), "{r}");
}

// ------------------------------------------------------------------ editing (our own media)

const W: u32 = 160;
const H: u32 = 90;

/// Three 4-second cameras (different scenes, own audio), a multi-camera source sequence by In
/// points, and a sequence holding one multi-camera clip on V1/A1. Returns (session, camera items,
/// source sequence, edit sequence).
/// #1362: with nothing selected in the Project panel, Create Multi-Camera Source Sequence and Merge
/// Clips take the media of the clips selected in the Timeline.
#[test]
fn multicam_from_clips_selected_in_the_timeline() {
    let dir = tmp_dir("mc-timeline");
    let files: Vec<PathBuf> = ["a.mov", "b.mov", "c.mov"].iter().map(|f| dir.join(f)).collect();
    for (f, sc) in files.iter().zip([DemoScene::OceanSunset, DemoScene::CityNight, DemoScene::Aurora]) {
        make_movie(f, sc, W, H, 48);
    }
    let mut s = Session::default();
    let refs: Vec<&Path> = files.iter().map(|p| p.as_path()).collect();
    let items = import(&mut s, &refs);
    let mut p = (*s.project).clone();
    let edit =
        p.new_sequence("Edit", filmcraft_project::SequenceSettings { width: W, height: H, frame_rate: FrameRate::FPS_24, ..Default::default() }, 1, 1, None);
    s.project = std::sync::Arc::new(p);
    s.state.active_sequence = Some(edit);
    for (k, item) in items.iter().enumerate() {
        s.set_playhead(FrameRate::FPS_24.tick_of(k as i64 * 48));
        s.execute("source.open", json!({"item": item.0})).unwrap();
        s.execute("source.overwrite", json!({})).unwrap();
    }
    s.execute("project.select", json!({"items": []})).unwrap();
    s.execute("timeline.select", json!({"clips": []})).unwrap();
    assert!(!s.is_enabled("clip.createMulticam"), "nothing selected anywhere");
    let clips: Vec<u64> = s.active_sequence().unwrap().video_tracks[0].items.iter().map(|c| c.id.0).collect();
    assert_eq!(clips.len(), 3);
    s.execute("timeline.select", json!({"clips": clips})).unwrap();
    assert!(s.is_enabled("clip.createMulticam") && s.is_enabled("clip.mergeClips"));
    // Merge Clips opens on them, and says why it can't merge three video clips
    assert!(s.execute("clip.mergeClips", json!({"method": "in"})).unwrap_err().to_string().contains("one video clip"));
    let r = s.execute("clip.createMulticam", json!({"method": "in"})).unwrap();
    let src = ItemId(r["sequence"].as_u64().unwrap());
    let cameras: Vec<ItemId> = s.project.sequence(src).unwrap().video_tracks.iter().filter_map(|t| t.items.first().map(|c| c.item)).collect();
    assert_eq!(cameras, items, "one camera per selected clip's media, in selection order");

    // one video clip and an audio-only one, selected in the Timeline: Merge Clips takes them
    s.state.active_sequence = Some(edit);
    let wav = dir.join("room.wav");
    std::fs::write(&wav, crate::voiceover::write_wav_f32(&vec![0.0; 48_000 * 2], 48_000)).unwrap();
    let audio = import(&mut s, &[wav.as_path()])[0];
    s.set_playhead(FrameRate::FPS_24.tick_of(200));
    s.execute("source.open", json!({"item": audio.0})).unwrap();
    s.execute("source.overwrite", json!({})).unwrap();
    let q = s.active_sequence().unwrap();
    let a = q.audio_tracks.iter().flat_map(|t| &t.items).find(|c| c.item == audio).unwrap().id.0;
    s.execute("project.select", json!({"items": []})).unwrap();
    s.execute("timeline.select", json!({"clips": [clips[0], a], "linked": false})).unwrap();
    assert!(s.is_enabled("clip.mergeClips"));
    let r = s.execute("clip.mergeClips", json!({"method": "in"})).unwrap();
    assert!(r["item"].as_u64().is_some(), "{r}");
}

/// Merge Clips of sound alone runs at the rate its reference plays at: an Interpret Footage rate
/// stored on sound alone, which a loaded project or an interchange import can hold, places the
/// sync as it does on a clip with picture.
#[test]
fn merging_sound_alone_runs_at_the_rate_its_reference_plays_at() {
    let mut s = Session::default();
    let sound = |s: &mut Session| ItemId(s.execute("file.newOfflineFile", json!({"video": false, "audio": true})).unwrap()["item"].as_u64().unwrap());
    let (reference, other) = (sound(&mut s), sound(&mut s));
    std::sync::Arc::make_mut(&mut s.project).item_mut(reference).and_then(|i| i.as_media_mut()).unwrap().interpret.frame_rate = Some(FrameRate::FPS_25);
    assert_ne!(s.project.item_rate(reference), FrameRate::default(), "the reference plays at a rate of its own");
    let r = on_items(&mut s, "clip.mergeClips", &[reference, other], json!({"method": "in"})).unwrap();
    let merged = s.project.sequence(ItemId(r["item"].as_u64().unwrap())).unwrap();
    assert_eq!(merged.settings.frame_rate, s.project.item_rate(reference));
}

fn mc_session(audio: &str) -> (Session, Vec<ItemId>, ItemId, ItemId) {
    let dir = tmp_dir("mc-edit");
    let files: Vec<PathBuf> = ["a.mov", "b.mov", "c.mov"].iter().map(|f| dir.join(f)).collect();
    for (f, sc) in files.iter().zip([DemoScene::OceanSunset, DemoScene::CityNight, DemoScene::Aurora]) {
        make_movie(f, sc, W, H, 96);
    }
    let mut s = Session::default();
    let refs: Vec<&Path> = files.iter().map(|p| p.as_path()).collect();
    let items = import(&mut s, &refs);
    let r = on_items(&mut s, "clip.createMulticam", &items, json!({"method": "in", "audio": audio, "cameraNames": "track"})).unwrap();
    let src = ItemId(r["sequence"].as_u64().unwrap());
    let mut p = (*s.project).clone();
    let edit =
        p.new_sequence("Cut", filmcraft_project::SequenceSettings { width: W, height: H, frame_rate: FrameRate::FPS_24, ..Default::default() }, 2, 2, None);
    s.project = std::sync::Arc::new(p);
    s.state.active_sequence = Some(edit);
    s.execute("source.open", json!({"item": src.0})).unwrap();
    s.execute("source.overwrite", json!({})).unwrap();
    s.set_playhead(Tick::ZERO);
    (s, items, src, edit)
}

fn v1(s: &Session) -> Vec<(i64, u32)> {
    let q = s.active_sequence().unwrap();
    let rate = q.settings.frame_rate;
    q.video_tracks[0].items.iter().map(|i| (rate.frame_at(i.start), i.multicam.unwrap().angle)).collect()
}

fn a1(s: &Session) -> Vec<(i64, u32)> {
    let q = s.active_sequence().unwrap();
    let rate = q.settings.frame_rate;
    q.audio_tracks[0].items.iter().map(|i| (rate.frame_at(i.start), i.multicam.unwrap().angle)).collect()
}

fn frame(s: &mut Session, f: i64) -> Vec<u8> {
    let t = s.sequence_rate().tick_of(f);
    s.set_playhead(t);
    s.render_program(1.0).unwrap().over_black_rgba8()
}

/// The frame of camera `item` at its media frame `f`, rendered alone.
fn camera_frame(s: &Session, item: ItemId, f: i64) -> Vec<u8> {
    let provider = s.media.provider(s.project.clone(), s.services.clone());
    filmcraft_render::render_item(&s.project, item, FrameRate::FPS_24.tick_of(f), 1.0, &provider).unwrap().over_black_rgba8()
}

#[test]
fn multicam_clip_structure_and_render() {
    let (mut s, items, src, _) = mc_session("camera1");
    let q = s.project.sequence(src).unwrap();
    let mc = q.multicam.as_ref().unwrap();
    assert_eq!(mc.cameras.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["Camera 1", "Camera 2", "Camera 3"]);
    assert_eq!(mc.audio, MulticamAudio::Camera1);
    assert_eq!((q.video_tracks.len(), q.audio_tracks.len()), (3, 3));
    // edited in as an enabled multi-camera clip on angle 0 (video and audio)
    assert_eq!(v1(&s), [(0, 0)]);
    assert_eq!(a1(&s), [(0, 0)]);
    let inspect = s.execute("multicam.inspect", json!({"frame": 10})).unwrap();
    assert_eq!(inspect["source"], src.0);
    assert_eq!(inspect["shown"], json!([0, 1, 2]));
    // the clip shows angle 0 only (not the composite, whose top track is camera 3)
    assert!(psnr(&frame(&mut s, 10), &camera_frame(&s, items[0], 10)) > 40.0);
    s.execute("multicam.switchAngle", json!({"camera": 3})).unwrap();
    assert_eq!(v1(&s), [(0, 2)]);
    assert!(psnr(&frame(&mut s, 10), &camera_frame(&s, items[2], 10)) > 40.0);
    // disabling multi-camera shows the plain nest (top track = camera 3 here, so pick camera 2)
    s.execute("multicam.switchAngle", json!({"camera": 2})).unwrap();
    let clip = s.active_sequence().unwrap().video_tracks[0].items[0].id;
    s.execute("timeline.select", json!({"clips": [clip.0]})).unwrap();
    s.execute("clip.multicamEnable", json!({"enabled": false})).unwrap();
    assert!(psnr(&frame(&mut s, 10), &camera_frame(&s, items[2], 10)) > 40.0, "plain nest: the top track");
    s.execute("clip.multicamEnable", json!({})).unwrap();
    assert!(psnr(&frame(&mut s, 10), &camera_frame(&s, items[1], 10)) > 40.0, "re-enabled, angle remembered");
    // the GPU plan draws the angle's media frame directly (one layer, no CPU pass) and matches
    let provider = s.media.provider(s.project.clone(), s.services.clone());
    let edit_id = s.state.active_sequence.unwrap();
    let t10 = FrameRate::FPS_24.tick_of(10);
    let plan = filmcraft_render::plan::plan_frame(
        &s.project,
        edit_id,
        t10,
        filmcraft_render::RenderOptions::default(),
        filmcraft_render::plan::DeviceCaps::ALL,
        &provider,
    );
    match &plan {
        filmcraft_render::plan::FramePlan::Layers { layers, .. } => {
            assert_eq!(layers.len(), 1);
            assert!(!matches!(layers[0].frame.data, filmcraft_frame::PixelData::RgbaF32(_)), "a decoded frame, not a CPU render");
        }
        _ => panic!("expected layers"),
    }
    let via_plan = filmcraft_render::plan::execute_cpu(&plan);
    s.set_playhead(t10);
    let reference = s.render_program(1.0).unwrap();
    assert!(psnr(&via_plan.over_black_rgba8(), &reference.over_black_rgba8()) > 40.0);
    // grid of the angles
    let provider = s.media.provider(s.project.clone(), s.services.clone());
    let (grid, angles) = filmcraft_render::multicam::render_grid(&s.project, src, Tick::ZERO, 0.25, &provider).unwrap();
    assert_eq!(angles, [0, 1, 2]);
    assert_eq!((grid.w, grid.h), (2 * 40, 2 * 23));
}

#[test]
fn switch_audio_follows_video() {
    let (mut s, _, src, _) = mc_session("switch");
    // audio follows video off (Premiere's default): only the picture switches
    s.execute("multicam.switchAngle", json!({"camera": 2, "frame": 5})).unwrap();
    assert_eq!((v1(&s), a1(&s)), (vec![(0, 1)], vec![(0, 0)]));
    s.execute("multicam.audioFollowsVideo", json!({"enabled": true})).unwrap();
    s.execute("multicam.switchAngle", json!({"camera": 3})).unwrap();
    assert_eq!((v1(&s), a1(&s)), (vec![(0, 2)], vec![(0, 2)]));
    // video only (Ctrl-click) leaves the audio alone; audio only switches just the audio
    s.execute("multicam.switchAngle", json!({"camera": 1, "videoOnly": true})).unwrap();
    assert_eq!((v1(&s), a1(&s)), (vec![(0, 0)], vec![(0, 2)]));
    s.execute("multicam.switchAngle", json!({"camera": 2, "audioOnly": true})).unwrap();
    assert_eq!((v1(&s), a1(&s)), (vec![(0, 0)], vec![(0, 1)]));
    // switching audio plays the selected angle's track of the source
    let q = s.project.sequence(src).unwrap();
    let on = q.multicam.as_ref().unwrap().audible_tracks(Some(1));
    assert_eq!(on, q.multicam.as_ref().unwrap().cameras[1].audio_tracks);
    let provider = s.media.provider(s.project.clone(), s.services.clone());
    let edit_seq = s.active_sequence().unwrap().clone();
    let mix = filmcraft_render::audio::mix_sequence(&s.project, &edit_seq, 24_000, 4_800, &provider);
    let only_b = filmcraft_render::audio::mix_sequence(&s.project, &q.with_angle_audio(Some(1)), 24_000, 4_800, &provider);
    let err = mix.channels[0].iter().zip(&only_b.channels[0]).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
    assert!(err < 1e-4, "multi-camera audio = camera 2's track ({err})");
    assert!(mix.channels[0].iter().any(|v| v.abs() > 1e-3), "audible");
    // undo steps back one switch at a time
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(a1(&s), [(0, 2)]);
}

/// Live switching from a simulated playback clock: play 0 → 84 at 24 fps, press 2 at frame 24,
/// 3 at frame 48, 3 again at 60 (no new edit), 1 at 72; stop at 84.
#[test]
fn live_switch_recording_from_playback_clock() {
    let (mut s, items, _, _) = mc_session("switch");
    s.execute("multicam.audioFollowsVideo", json!({"enabled": true})).unwrap();
    let undo_before = s.history.undo.len();
    let presses: [(i64, u64); 4] = [(24, 2), (48, 3), (60, 3), (72, 1)];
    let rate = s.sequence_rate();
    s.execute("multicam.recordStart", json!({"frame": 0})).unwrap();
    for f in 0..=84i64 {
        // the clock: one tick per frame
        s.set_playhead(rate.tick_of(f));
        if let Some((_, cam)) = presses.iter().find(|(pf, _)| *pf == f) {
            s.execute("multicam.cut", json!({"camera": cam})).unwrap();
            // the cut is live: the program shows the new angle from this frame on
            let want = items[*cam as usize - 1];
            assert!(psnr(&frame(&mut s, f + 2), &camera_frame(&s, want, f + 2)) > 40.0, "live cut at {f}");
            s.set_playhead(rate.tick_of(f));
        }
    }
    let r = s.execute("multicam.recordStop", json!({"frame": 84})).unwrap();
    assert_eq!(r["cuts"], 4);
    // 0–24 cam 1, 24–48 cam 2, 48–72 cam 3 (the second press of 3 adds no edit), 72–96 cam 1
    // (healed with the untouched rest of the clip after the stop point)
    let expect = vec![(0, 0), (24, 1), (48, 2), (72, 0)];
    assert_eq!(v1(&s), expect);
    assert_eq!(a1(&s), expect, "audio followed the video");
    assert_eq!(s.history.undo.len(), undo_before + 1, "one undo step for the whole pass");
    assert_eq!(s.history.undo.last().unwrap().0, "Record Multi-Camera");
    // pieces are continuous in source time
    let q = s.active_sequence().unwrap();
    for w in q.video_tracks[0].items.windows(2) {
        assert_eq!(w[0].source_out(), w[1].source_in);
        assert!(w[0].link.is_some());
    }
    // a second pass changes only its own range and is its own undo step
    s.execute("multicam.recordStart", json!({"frame": 30})).unwrap();
    s.execute("multicam.cut", json!({"camera": 3, "frame": 30})).unwrap();
    s.execute("multicam.recordStop", json!({"frame": 40})).unwrap();
    assert_eq!(v1(&s), vec![(0, 0), (24, 1), (30, 2), (40, 1), (48, 2), (72, 0)]);
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(v1(&s), expect);
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(v1(&s), vec![(0, 0)]);
    // stopped: a key press switches the clip at the playhead instead of cutting
    s.execute("multicam.cut", json!({"camera": 2, "frame": 10})).unwrap();
    assert_eq!(v1(&s), vec![(0, 1)]);
}

/// Playback that stops by itself holds the pass open: a camera key pressed before the stop showed
/// cuts at the stop, in the same undo step, and any other edit ends the pass before it runs.
#[test]
fn a_held_pass_takes_late_keys_and_ends_before_another_edit() {
    let (mut s, _, _, _) = mc_session("switch");
    let undo_before = s.history.undo.len();
    s.execute("multicam.recordStart", json!({"frame": 0})).unwrap();
    s.execute("multicam.cut", json!({"camera": 2, "frame": 24})).unwrap();
    let r = s.execute("multicam.recordStop", json!({"frame": 95, "hold": true})).unwrap();
    assert_eq!(r["recording"], true, "held, not ended");
    // the late key: the playhead has moved on, the cut lands at the stop and shows on its frame
    s.set_playhead(Tick::ZERO);
    s.execute("multicam.selectCamera3", json!({})).unwrap();
    assert!(s.mcrec.held());
    assert_eq!(v1(&s), vec![(0, 0), (24, 1), (95, 2)]);
    assert_eq!(s.history.undo.len(), undo_before + 1, "one undo step for the pass and its late key");
    // an undo ends the pass first, then takes all of it back
    s.execute("edit.undo", json!({})).unwrap();
    assert!(!s.mcrec.active(), "the undo ended the pass");
    assert_eq!(v1(&s), vec![(0, 0)]);
    assert_eq!(s.history.undo.len(), undo_before);
}

/// The History panel undoes and redoes through `Session::undo` / `redo`, not the command: that ends a
/// held pass first too, so its cuts are never replayed over the state chosen there, and redo keeps
/// the pass.
#[test]
fn a_direct_undo_ends_a_held_pass_and_keeps_redo() {
    let (mut s, _, _, _) = mc_session("switch");
    let undo_before = s.history.undo.len();
    s.execute("multicam.recordStart", json!({"frame": 0})).unwrap();
    s.execute("multicam.cut", json!({"camera": 2, "frame": 24})).unwrap();
    s.execute("multicam.recordStop", json!({"frame": 95, "hold": true})).unwrap();
    assert!(s.mcrec.held());
    assert!(s.undo().is_some());
    assert!(!s.mcrec.active(), "the undo ended the pass");
    assert_eq!(v1(&s), vec![(0, 0)]);
    assert_eq!(s.history.undo.len(), undo_before);
    // nothing replays the pass later: another command leaves the undone state and the redo alone
    s.execute("multicam.recordStop", json!({})).unwrap();
    assert_eq!(v1(&s), vec![(0, 0)]);
    assert!(s.history.can_redo(), "the pass can be redone");
    assert!(s.redo().is_some());
    assert!(v1(&s).contains(&(24, 1)), "the redone pass has its cut: {:?}", v1(&s));
}

#[test]
fn mixed_recording_cuts_preserve_audio_scope() {
    let (mut s, _, _, _) = mc_session("switch");
    s.execute("multicam.audioFollowsVideo", json!({"enabled": true})).unwrap();
    let before = s.project.clone();
    s.execute("multicam.recordStart", json!({"frame": 0})).unwrap();
    let cut = |s: &mut Session, frame: i64, camera: u64, video_only: bool| {
        s.execute("multicam.cut", json!({"frame": frame, "camera": camera, "videoOnly": video_only})).unwrap();
    };
    cut(&mut s, 12, 3, true);
    assert_eq!(a1(&s), [(0, 0), (12, 0)]);
    cut(&mut s, 24, 2, false);
    cut(&mut s, 48, 3, true);
    assert_eq!(a1(&s), [(0, 0), (12, 0), (24, 1), (48, 1)], "a video-only cut keeps the preceding audio live");
    cut(&mut s, 72, 3, false);
    cut(&mut s, 72, 2, true);
    s.execute("multicam.recordStop", json!({"frame": 84})).unwrap();
    assert_eq!(v1(&s), [(0, 0), (12, 2), (24, 1), (48, 2), (72, 1), (84, 0)]);
    assert_eq!(a1(&s), [(0, 0), (12, 0), (24, 1), (48, 1), (72, 2), (84, 0)]);
    let q = s.active_sequence().unwrap();
    for frame in [0, 12, 24, 48, 72, 84] {
        let t = q.settings.frame_rate.tick_of(frame);
        let video = q.video_tracks[0].item_at(t).unwrap();
        let audio = q.audio_tracks[0].item_at(t).unwrap();
        assert!(video.link.is_some() && video.link == audio.link, "paired splits remain linked at frame {frame}");
    }
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(s.project, before);
}

#[test]
fn recorded_video_only_cut_keeps_audio_for_a_later_camera_edit() {
    let (mut s, _, _, _) = mc_session("switch");
    s.execute("multicam.audioFollowsVideo", json!({"enabled": true})).unwrap();
    s.execute("multicam.recordStart", json!({"frame": 0})).unwrap();
    s.execute("multicam.cut", json!({"frame": 24, "camera": 2})).unwrap();
    s.execute("multicam.cut", json!({"frame": 48, "camera": 3, "videoOnly": true})).unwrap();
    s.execute("multicam.recordStop", json!({"frame": 84})).unwrap();
    s.execute("multicam.cutToCamera", json!({"frame": 60, "camera": 1})).unwrap();
    assert_eq!(v1(&s), [(0, 0), (24, 1), (48, 2), (60, 0), (84, 0)]);
    assert_eq!(a1(&s), [(0, 0), (24, 1), (48, 1), (60, 0), (84, 0)], "the later edit switches linked audio from frame 60");
}

#[test]
fn cut_to_camera_in_the_first_half_of_a_dissolve_does_not_change_the_picture_before_the_playhead() {
    let (mut s, _, _, _) = mc_session("switch");
    s.execute("multicam.cutToCamera", json!({"frame": 48, "camera": 2})).unwrap();
    assert_eq!(v1(&s), [(0, 0), (48, 1)]);
    let first = s.active_sequence().unwrap().video_tracks[0].items[0].id.0;
    s.execute("sequence.applyVideoTransition", json!({"clip": first, "edge": "out", "frames": 24})).unwrap();
    let transitions = |s: &Session| s.active_sequence().unwrap().video_tracks[0].transitions.len();
    assert_eq!(transitions(&s), 1);
    s.execute("multicam.cutToCamera", json!({"frame": 42, "camera": 3})).unwrap();
    assert_eq!(v1(&s), [(0, 0), (42, 2), (48, 1)]);
    assert_eq!(transitions(&s), 0, "the outgoing side of the dissolve would play the new angle before the playhead");
}

#[test]
fn cut_to_camera_in_the_second_half_of_a_dissolve_does_not_move_it() {
    let (mut s, _, _, _) = mc_session("switch");
    s.execute("multicam.cutToCamera", json!({"frame": 48, "camera": 2})).unwrap();
    let first = s.active_sequence().unwrap().video_tracks[0].items[0].id.0;
    s.execute("sequence.applyVideoTransition", json!({"clip": first, "edge": "out", "frames": 24})).unwrap();
    let spans = |s: &Session| s.active_sequence().unwrap().video_tracks[0].transitions.iter().map(|t| (t.start, t.duration)).collect::<Vec<_>>();
    let before = spans(&s);
    assert_eq!(before.len(), 1);
    s.execute("multicam.cutToCamera", json!({"frame": 54, "camera": 3})).unwrap();
    assert_eq!(v1(&s), [(0, 0), (48, 1), (54, 2)]);
    assert_eq!(spans(&s), before);
}

#[test]
fn recorded_audio_change_keeps_its_matching_picture_edit() {
    let (mut s, _, _, _) = mc_session("switch");
    s.execute("multicam.audioFollowsVideo", json!({"enabled": true})).unwrap();
    s.execute("multicam.recordStart", json!({"frame": 0})).unwrap();
    s.execute("multicam.cut", json!({"frame": 12, "camera": 2, "videoOnly": true})).unwrap();
    s.execute("multicam.cut", json!({"frame": 24, "camera": 2})).unwrap();
    s.execute("multicam.cut", json!({"frame": 36, "camera": 2})).unwrap();
    s.execute("multicam.recordStop", json!({"frame": 84})).unwrap();
    assert_eq!(v1(&s), [(0, 0), (12, 1), (24, 1), (84, 0)], "retain the audio change but heal the repeated switch");
    assert_eq!(a1(&s), [(0, 0), (12, 0), (24, 1), (84, 0)]);
    s.execute("multicam.switchAngle", json!({"frame": 30, "camera": 3})).unwrap();
    assert_eq!(v1(&s), [(0, 0), (12, 1), (24, 2), (84, 0)]);
    assert_eq!(a1(&s), [(0, 0), (12, 0), (24, 2), (84, 0)]);
}

#[test]
fn video_only_recording_preserves_the_rendered_audio_fades() {
    let (mut s, _, _, _) = mc_session("switch");
    let clip = s.active_sequence().unwrap().audio_tracks[0].items[0].id.0;
    for edge in ["in", "out"] {
        s.execute("sequence.applyAudioTransition", json!({"clip": clip, "edge": edge, "frames": 40})).unwrap();
    }
    let before = multicam_fade_mix(&s);
    assert!(before[0].iter().any(|sample| sample.abs() > 1e-3));
    s.execute("multicam.audioFollowsVideo", json!({"enabled": true})).unwrap();
    s.execute("multicam.recordStart", json!({"frame": 0})).unwrap();
    for (frame, camera) in [(12, 2), (24, 3), (72, 2)] {
        s.execute("multicam.cut", json!({"frame": frame, "camera": camera, "videoOnly": true})).unwrap();
    }
    s.execute("multicam.recordStop", json!({"frame": 84})).unwrap();
    let after = multicam_fade_mix(&s);
    for (a, b) in before.iter().flatten().zip(after.iter().flatten()) {
        assert!((a - b).abs() < 1e-5, "a picture-only cut changed a faded sample: {a} vs {b}");
    }
    let seq = s.active_sequence().unwrap();
    let audio = &seq.audio_tracks[0];
    assert_eq!(audio.transitions.len(), 2);
    assert_eq!(audio.transitions[0].to, Some(audio.items.first().unwrap().id));
    assert_eq!(audio.transitions[1].from, Some(audio.items.last().unwrap().id));
    for (picture, sound) in seq.video_tracks[0].items.iter().zip(&audio.items) {
        assert_eq!(picture.range(), sound.range());
        assert!(picture.link.is_some() && picture.link == sound.link);
    }

    assert_multicam_fades_survive_timing_edits(&mut s, &after);

    let seq = s.active_sequence().unwrap();
    let audio = &seq.audio_tracks[0];
    let fade = audio.transitions[0].id.0;
    let middle = audio.item_at(seq.settings.frame_rate.tick_of(30)).unwrap().id.0;
    for frames in [6, 40] {
        s.execute("sequence.setTransition", json!({"transition": fade, "frames": frames})).unwrap();
        let seq = s.active_sequence().unwrap();
        assert_eq!(seq.audio_tracks[0].transitions[0].duration, seq.settings.frame_rate.tick_of(frames));
    }
    s.execute("clip.audioGain", json!({"clips": [middle], "mode": "set", "db": -6.0})).unwrap();
    let adjusted = multicam_fade_mix(&s);
    let window = 60_000..62_000; // frame 30, inside both the middle piece and the fade-in
    let gain = 10.0_f32.powf(-6.0 / 20.0);
    assert!(before[0][window.clone()].iter().any(|v| v.abs() > 1e-3));
    for (old, new) in before[0][window.clone()].iter().zip(&adjusted[0][window]) {
        assert!((new - old * gain).abs() < 1e-5, "the fade must follow the audio piece under the playhead");
    }
}

fn multicam_fade_mix(s: &Session) -> Vec<Vec<f32>> {
    let provider = s.media.provider(s.project.clone(), s.services.clone());
    filmcraft_render::audio::mix_sequence(&s.project, s.active_sequence().unwrap(), 0, 4 * 48_000, &provider).channels
}

/// The 40-frame fades are a continuity control for Roll, Rate Stretch and Undo.
fn assert_multicam_fades_survive_timing_edits(s: &mut Session, after: &[Vec<f32>]) {
    let seq = s.active_sequence().unwrap();
    let audio = &seq.audio_tracks[0];
    let rate = seq.settings.frame_rate;
    assert_eq!(audio.items[1].start, rate.tick_of(12));
    assert_eq!(audio.items[2].start, rate.tick_of(24));
    let first = audio.items[0].id.0;
    let fade_in = audio.transitions[0].id.0;
    let rolls = [0, audio.items.len() - 2].map(|i| {
        let left = &audio.items[i];
        let right = &audio.items[i + 1];
        (left.id.0, right.id.0, right.start + rate.tick_of(3))
    });
    let transitions = audio.transitions.clone();
    let before_edits = s.project.clone();
    for (left, right, new_cut) in rolls {
        let result = s.execute("timeline.roll", json!({"left": left, "right": right, "deltaFrames": 3, "followLinks": false})).unwrap();
        assert_eq!(result["delta"], rate.tick_of(3).0);
        let rolled = &s.active_sequence().unwrap().audio_tracks[0];
        assert_eq!(rolled.item(ClipId(right)).unwrap().start, new_cut);
        assert_eq!(rolled.transitions, transitions, "an internal roll keeps both 40-frame fades");
        for (expected, actual) in after.iter().flatten().zip(multicam_fade_mix(s).iter().flatten()) {
            assert!((expected - actual).abs() < 1e-5, "the internal roll must preserve the gain ramp");
        }
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(s.project, before_edits, "one Undo restores the cut and its fades");
    }

    s.execute("timeline.rateStretch", json!({"clip": first, "edge": "out", "deltaFrames": -3, "linked": false})).unwrap();
    let stretched = &s.active_sequence().unwrap().audio_tracks[0];
    let transition = &stretched.transitions[0];
    assert_eq!(transition.id.0, fade_in);
    assert_eq!(transition.duration, rate.tick_of(40), "keep the requested fade for a later extension");
    assert_eq!(stretched.multicam_fade_span(transition).unwrap().end(), rate.tick_of(9));
    let clipped = multicam_fade_mix(s);
    s.execute("sequence.removeTransition", json!({"transitions": [fade_in]})).unwrap();
    let dry = multicam_fade_mix(s);
    let inside = 6 * 2000..7 * 2000;
    assert!(clipped[0][inside.clone()].iter().zip(&dry[0][inside]).any(|(wet, dry)| (wet - dry).abs() > 1e-3));
    let beyond_gap = 12 * 2000..24 * 2000;
    assert!(dry[0][beyond_gap.clone()].iter().any(|sample| sample.abs() > 1e-3));
    assert_eq!(clipped[0][beyond_gap.clone()], dry[0][beyond_gap], "the requested fade stops at the break in continuity");
    s.execute("edit.undo", json!({})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(s.project, before_edits);
}

#[test]
fn overlapping_multicam_fades_use_the_later_transition_in_the_overlap() {
    let (mut s, _, _, _) = mc_session("switch");
    let clip = s.active_sequence().unwrap().audio_tracks[0].items[0].id.0;
    s.execute("sequence.applyAudioTransition", json!({"clip": clip, "edge": "in", "frames": 12})).unwrap();
    s.execute("sequence.applyAudioTransition", json!({"clip": clip, "edge": "out", "frames": 48})).unwrap();
    let fade_in = s.active_sequence().unwrap().audio_tracks[0].transitions[0].id.0;
    // Frames 52..60 of a 96-frame clip initially contain only the fade-out.
    let render_overlap = |s: &Session| {
        let provider = s.media.provider(s.project.clone(), s.services.clone());
        filmcraft_render::audio::mix_sequence(&s.project, s.active_sequence().unwrap(), 52 * 2000, 8 * 2000, &provider).channels
    };
    let fade_out_alone = render_overlap(&s);
    assert!(fade_out_alone[0].iter().any(|sample| sample.abs() > 1e-3));
    s.execute("sequence.setTransition", json!({"transition": fade_in, "frames": 72})).unwrap();
    let check = |s: &Session| {
        for (actual, expected) in render_overlap(s).iter().flatten().zip(fade_out_alone.iter().flatten()) {
            assert!((actual - expected).abs() < 1e-5, "overlapping an earlier fade changed the fade-out: {actual} vs {expected}");
        }
    };
    check(&s);
    s.execute("multicam.recordStart", json!({"frame": 0})).unwrap();
    s.execute("multicam.cut", json!({"frame": 56, "camera": 2, "videoOnly": true})).unwrap();
    s.execute("multicam.recordStop", json!({"frame": 84})).unwrap();
    check(&s);
}

#[test]
fn flatten_replaces_with_camera_clips() {
    let (mut s, items, _, _) = mc_session("switch");
    s.execute("multicam.audioFollowsVideo", json!({"enabled": true})).unwrap();
    s.execute("multicam.recordStart", json!({"frame": 0})).unwrap();
    s.execute("multicam.cut", json!({"camera": 2, "frame": 30})).unwrap();
    s.execute("multicam.cut", json!({"camera": 3, "frame": 60})).unwrap();
    s.execute("multicam.recordStop", json!({"frame": 96})).unwrap();
    let before: Vec<Vec<u8>> = [5, 35, 70].iter().map(|f| frame(&mut s, *f)).collect();
    let all: Vec<u64> = s.active_sequence().unwrap().all_tracks().flat_map(|t| t.items.iter().map(|i| i.id.0)).collect();
    s.execute("timeline.select", json!({"clips": all})).unwrap();
    let r = s.execute("clip.multicamFlatten", json!({})).unwrap();
    assert_eq!(r["flattened"], 6);
    let q = s.active_sequence().unwrap().clone();
    let v: Vec<(ItemId, i64, i64)> = q.video_tracks[0].items.iter().map(|i| (i.item, i.start.0, i.source_in.0)).collect();
    let rate = q.settings.frame_rate;
    assert_eq!(v, vec![(items[0], 0, 0), (items[1], rate.tick_of(30).0, rate.tick_of(30).0), (items[2], rate.tick_of(60).0, rate.tick_of(60).0)]);
    assert!(q.all_tracks().flat_map(|t| t.items.iter()).all(|i| i.multicam.is_none()));
    let a: Vec<ItemId> = q.audio_tracks[0].items.iter().map(|i| i.item).collect();
    assert_eq!(a, vec![items[0], items[1], items[2]], "audio flattened to the switched cameras");
    for (i, f) in [5, 35, 70].iter().enumerate() {
        assert!(psnr(&before[i], &frame(&mut s, *f)) > 45.0, "flattened frame {f} looks the same");
    }
    // linked camera video/audio stay linked
    assert_eq!(q.video_tracks[0].items[1].link, q.audio_tracks[0].items[1].link);
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(v1(&s).len(), 3);
}

#[test]
fn edit_cameras_and_save_load() {
    let (mut s, _, src, _) = mc_session("all");
    s.execute("multicam.editCameras", json!({"sequence": src.0, "cameras": [{"angle": 1, "name": "Wide", "enabled": false}], "audio": "switch"})).unwrap();
    let mc = s.project.sequence(src).unwrap().multicam.clone().unwrap();
    assert_eq!((mc.cameras[1].name.as_str(), mc.cameras[1].enabled, mc.audio), ("Wide", false, MulticamAudio::SwitchAudio));
    assert_eq!(mc.shown_angles(), [0, 2]);
    // keys pick from the shown cameras: camera 2 is angle 2 now
    s.execute("multicam.switchAngle", json!({"camera": 2})).unwrap();
    assert_eq!(v1(&s), [(0, 2)]);
    assert!(s.execute("multicam.switchAngle", json!({"camera": 3})).is_err());
    let dir = tmp_dir("mc-save");
    let path = dir.join("mc.fcproj").to_string_lossy().into_owned();
    s.execute("file.save", json!({"path": path})).unwrap();
    let bytes = std::fs::read(&path).unwrap();
    let doc: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(doc["schema_version"], filmcraft_format::SCHEMA_VERSION);
    let mut t = Session::default();
    t.execute("file.open", json!({"path": path})).unwrap();
    assert_eq!(*t.project, *s.project, "multi-camera data survives save/load");
    assert_eq!(t.project.sequence(src).unwrap().multicam.as_ref().unwrap().cameras[1].name, "Wide");
}

#[test]
fn any_nest_can_be_multicam() {
    // a plain nested sequence with two video tracks: angles are its tracks
    let (mut s, items, _, _) = mc_session("camera1");
    let mut p = (*s.project).clone();
    let rate = FrameRate::FPS_24;
    let nest = p.new_sequence("Nest", filmcraft_project::SequenceSettings { width: W, height: H, frame_rate: rate, ..Default::default() }, 2, 0, None);
    for (k, it) in items[..2].iter().enumerate() {
        let mut v = p
            .make_track_item(*it, filmcraft_project::TrackKind::Video, Tick::ZERO, filmcraft_time::TimeRange::new(Tick::ZERO, rate.tick_of(48)), rate)
            .unwrap();
        for e in &mut v.effects {
            filmcraft_project::resolve_auto_points(e, (W, H), (W, H));
        }
        p.sequence_mut(nest).unwrap().video_tracks[k].items.push(v);
    }
    let edit = s.state.active_sequence.unwrap();
    let mut v =
        p.make_track_item(nest, filmcraft_project::TrackKind::Video, Tick::ZERO, filmcraft_time::TimeRange::new(Tick::ZERO, rate.tick_of(48)), rate).unwrap();
    assert!(v.multicam.is_none(), "plain nests start as plain nests");
    for e in &mut v.effects {
        filmcraft_project::resolve_auto_points(e, (W, H), (W, H));
    }
    let clip = v.id;
    let q = p.sequence_mut(edit).unwrap();
    q.video_tracks[1].items.push(v);
    s.project = std::sync::Arc::new(p);
    assert!(psnr(&frame(&mut s, 3), &camera_frame(&s, items[1], 3)) > 40.0, "nest: top track");
    s.execute("timeline.select", json!({"clips": [clip.0]})).unwrap();
    s.execute("clip.multicamEnable", json!({})).unwrap();
    assert!(psnr(&frame(&mut s, 3), &camera_frame(&s, items[0], 3)) > 40.0, "angle 0 = track V1 of the nest");
    s.execute("multicam.switchAngle", json!({"clips": [clip.0], "angle": 1})).unwrap();
    assert!(psnr(&frame(&mut s, 3), &camera_frame(&s, items[1], 3)) > 40.0);
}

#[test]
fn camera_keys_cut_and_select() {
    let (mut s, _, _, _) = mc_session("camera1");
    // Ctrl+2 at frame 30: an edit there, camera 2 after it
    s.set_playhead(FrameRate::FPS_24.tick_of(30));
    s.execute("multicam.cutToCamera2", json!({})).unwrap();
    assert_eq!(v1(&s), [(0, 0), (30, 1)]);
    // Ctrl+3 at the existing edit: no new edit, the right piece switches
    s.execute("multicam.cutToCamera3", json!({})).unwrap();
    assert_eq!(v1(&s), [(0, 0), (30, 2)]);
    // 2 while stopped switches the clip under the playhead
    s.set_playhead(FrameRate::FPS_24.tick_of(10));
    s.execute("multicam.selectCamera2", json!({})).unwrap();
    assert_eq!(v1(&s), [(0, 1), (30, 2)]);
    // the keys are bound by default
    let platform = craft::keymap::Platform::current();
    let bound = |id: &str, keys: &str| {
        let want = craft::keymap::Trigger::parse(keys).unwrap().effective(platform).portable();
        s.shortcuts.for_command(id).iter().any(|b| craft::keymap::Trigger::parse(&b.0).is_ok_and(|t| t.effective(platform).portable() == want))
    };
    assert!(bound("multicam.selectCamera1", "1"));
    assert!(bound("multicam.cutToCamera2", "Ctrl+2"));
    // ⌃9 is Premiere's macOS key; off macOS Ctrl+9 is Toggle All Audio Targets (⌘9 there), which
    // wins, so Cut to Camera 9 has no default key on Windows, Linux and FreeBSD
    assert_eq!(bound("multicam.cutToCamera9", "Ctrl+9"), cfg!(target_os = "macos"));
    assert!(bound("timeline.toggleAllAudioTargets", "Cmd+9"));
    assert_eq!(s.shortcuts.for_command("multicam.cutToCamera9").is_empty(), !cfg!(target_os = "macos"));
}

/// Colour of camera `k` (0-based) in the many-angle tests: distinct reds and greens.
fn cam_rgb(k: usize) -> [u8; 3] {
    [(k * 12) as u8, (250 - k * 12) as u8, 128]
}

/// `n` colour-matte cameras (64×36, 4 s) in a multi-camera source sequence, edited into a sequence
/// on V1/A1. Returns (session, source sequence).
fn many_angles(n: usize) -> (Session, ItemId) {
    let mut s = Session::default();
    let mut items = Vec::new();
    for k in 0..n {
        let [r, g, b] = cam_rgb(k);
        let hex = format!("#{r:02x}{g:02x}{b:02x}");
        let r = s.execute("file.newColorMatte", json!({"color": hex, "seconds": 4.0, "width": 64, "height": 36, "name": format!("Cam {}", k + 1)})).unwrap();
        items.push(ItemId(r["item"].as_u64().unwrap()));
    }
    let r = on_items(&mut s, "clip.createMulticam", &items, json!({"method": "in", "cameraNames": "clip"})).unwrap();
    let src = ItemId(r["sequence"].as_u64().unwrap());
    let mut p = (*s.project).clone();
    let edit =
        p.new_sequence("Cut", filmcraft_project::SequenceSettings { width: 64, height: 36, frame_rate: FrameRate::FPS_24, ..Default::default() }, 2, 2, None);
    s.project = std::sync::Arc::new(p);
    s.state.active_sequence = Some(edit);
    s.execute("source.open", json!({"item": src.0})).unwrap();
    s.execute("source.overwrite", json!({})).unwrap();
    s.set_playhead(FrameRate::FPS_24.tick_of(10));
    (s, src)
}

/// A media source that records the scale of every frame request.
struct Recording {
    inner: filmcraft_media::SharedSource,
    scales: std::sync::Arc<std::sync::Mutex<Vec<f32>>>,
}

impl filmcraft_media::MediaSource for Recording {
    fn info(&self) -> &filmcraft_media::MediaInfo {
        self.inner.info()
    }
    fn video_frame(&self, req: filmcraft_media::FrameRequest) -> filmcraft_media::Result<std::sync::Arc<filmcraft_frame::VideoFrame>> {
        self.scales.lock().unwrap().push(req.scale);
        self.inner.video_frame(req)
    }
    fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
        self.inner.audio(start, frames, sample_rate)
    }
}

#[test]
fn more_than_sixteen_angles_page_and_switch() {
    let (mut s, src) = many_angles(20);
    assert_eq!(s.project.sequence(src).unwrap().multicam.as_ref().unwrap().cameras.len(), 20);
    // automatic layout: 4×4 pages, two of them
    let g = s.execute("multicam.grid", json!({})).unwrap();
    assert_eq!((g["cols"].as_u64(), g["rows"].as_u64(), g["pages"].as_u64(), g["page"].as_u64()), (Some(4), Some(4), Some(2), Some(0)));
    assert_eq!(g["cells"].as_array().unwrap().len(), 16);
    assert_eq!(g["cells"][0]["active"], true, "angle 0 is on");
    // page 2 holds cameras 17–20
    s.execute("multicam.nextPage", json!({})).unwrap();
    let g = s.execute("multicam.grid", json!({})).unwrap();
    let cams: Vec<u64> = g["cells"].as_array().unwrap().iter().map(|c| c["camera"].as_u64().unwrap()).collect();
    assert_eq!((g["page"].as_u64(), cams), (Some(1), vec![17, 18, 19, 20]));
    assert_eq!(g["cells"][3]["name"], "Cam 20");
    // past the last page clamps
    assert_eq!(s.execute("multicam.nextPage", json!({})).unwrap()["page"], 1);
    // keys 1–9 pick cameras on the shown page: 2 → camera 18 (angle 17)
    s.execute("multicam.selectCamera2", json!({})).unwrap();
    assert_eq!(v1(&s), [(0, 17)]);
    assert_eq!(a1(&s), [(0, 0)], "audio follows video is off");
    // absolute cameras beyond 16 switch from any page; angle is 0-based
    s.execute("multicam.page", json!({"page": 0})).unwrap();
    s.execute("multicam.cut", json!({"camera": 20})).unwrap();
    assert_eq!(v1(&s), [(0, 19)]);
    // Ctrl+3 on page 1 at frame 30: an edit, camera 3 after it
    s.set_playhead(FrameRate::FPS_24.tick_of(30));
    s.execute("multicam.cutToCamera3", json!({})).unwrap();
    assert_eq!(v1(&s), [(0, 19), (30, 2)]);
    // the program shows the switched angle's colour
    let px = frame(&mut s, 40);
    let c = &px[(18 * 64 + 32) * 4..][..3];
    assert!(c.iter().zip(cam_rgb(2)).all(|(a, b)| (*a as i32 - b as i32).abs() <= 3), "{c:?}");
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(v1(&s), [(0, 19)]);
    // fixed layouts re-page: 3×3 → three pages; 2×2 → five; switching layout resets the page
    s.execute("multicam.gridLayout", json!({"layout": "3x3"})).unwrap();
    assert_eq!(s.execute("multicam.page", json!({"page": 7})).unwrap(), json!({"page": 2, "pages": 3}));
    let g = s.execute("multicam.grid", json!({})).unwrap();
    assert_eq!(g["cells"].as_array().unwrap().len(), 2, "cameras 19 and 20");
    assert_eq!(g["cells"][1]["active"], true, "camera 20 is on");
    s.execute("multicam.gridLayout", json!({"layout": "2x2"})).unwrap();
    let g = s.execute("multicam.grid", json!({})).unwrap();
    assert_eq!((g["page"].as_u64(), g["pages"].as_u64(), g["layout"].as_str()), (Some(0), Some(5), Some("2x2")));
    assert!(s.execute("multicam.gridLayout", json!({"layout": "5x5"})).is_err());
    // the view settings are editor state: they survive a state round trip
    let st: crate::EditorState = serde_json::from_value(serde_json::to_value(&s.state).unwrap()).unwrap();
    assert_eq!(st.multicam_view.layout, Some(2));
}

#[test]
fn grid_pages_decode_only_their_angles_at_reduced_resolution() {
    let (mut s, src) = many_angles(20);
    let scales = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let provider = s.media.provider(s.project.clone(), s.services.clone());
    let recording = {
        let scales = scales.clone();
        move |item: ItemId| {
            use filmcraft_render::SourceProvider;
            provider.source(item).map(|inner| std::sync::Arc::new(Recording { inner, scales: scales.clone() }) as filmcraft_media::SharedSource)
        }
    };
    let t = FrameRate::FPS_24.tick_of(10);
    let (img, angles) = filmcraft_render::multicam::render_grid_page(&s.project, src, t, 0.25, None, 1, &recording).unwrap();
    assert_eq!(angles, [16, 17, 18, 19]);
    // 4×4 cells of 16×9 (¼ of 64×36): only the page's four angles decoded, each at ¼ scale
    assert_eq!((img.w, img.h), (64, 36));
    let asked = scales.lock().unwrap().clone();
    assert_eq!(asked.len(), 4, "{asked:?}");
    assert!(asked.iter().all(|s| (*s - 0.25).abs() < 1e-6), "{asked:?}");
    // cell 0 is camera 17, cell 3 camera 20; empty cells are black
    let px = img.over_black_rgba8();
    let at = |x: usize, y: usize| px[(y * 64 + x) * 4..][..3].to_vec();
    for (cell, cam) in [(0usize, 16usize), (3, 19)] {
        let c = at(cell % 4 * 16 + 8, cell / 4 * 9 + 4);
        assert!(c.iter().zip(cam_rgb(cam)).all(|(a, b)| (*a as i32 - b as i32).abs() <= 3), "cell {cell}: {c:?}");
    }
    assert_eq!(at(8, 20), [0, 0, 0]);
    // Auto-Adjust Multi-Camera Playback Quality: the view asks for a lower cell scale while playing
    let q =
        |s: &mut Session, playing: bool| s.execute("multicam.grid", json!({"cellPixels": 16.0, "playing": playing})).unwrap()["cellScale"].as_f64().unwrap();
    assert_eq!((q(&mut s, false), q(&mut s, true)), (0.25, 0.25));
    s.execute("multicam.autoAdjustQuality", json!({})).unwrap();
    assert_eq!((q(&mut s, false), q(&mut s, true)), (0.25, 0.0625));
}

#[test]
fn selection_top_down_and_view_toggles() {
    let (mut s, src) = many_angles(3);
    // a second multi-camera clip of the same source stacked on V2
    let edit = s.state.active_sequence.unwrap();
    s.execute("timeline.place", json!({"item": src.0, "track": "V2", "frame": 0})).unwrap();
    let ids = |s: &Session| {
        let q = s.project.sequence(edit).unwrap();
        (q.video_tracks[0].items[0].id.0, q.video_tracks[1].items[0].id.0)
    };
    let (low, high) = ids(&s);
    // untargeted tracks: lowest first by default, topmost with Selection Top Down
    let clip = |s: &mut Session| s.execute("multicam.inspect", json!({})).unwrap()["clip"].as_u64().unwrap();
    let expect_default = clip(&mut s);
    assert!(expect_default == low || expect_default == high);
    s.execute("multicam.selectionTopDown", json!({"enabled": true})).unwrap();
    let top = clip(&mut s);
    s.execute("multicam.selectionTopDown", json!({"enabled": false})).unwrap();
    let bottom = clip(&mut s);
    assert_eq!((top, bottom), (high, low));
    // preview monitor on by default; transmit has no device yet
    assert!(s.state.multicam_view.show_preview);
    assert_eq!(s.execute("multicam.showPreviewMonitor", json!({})).unwrap()["enabled"], false);
    let t = s.execute("multicam.transmitView", json!({})).unwrap();
    assert_eq!((t["enabled"].as_bool(), t["device"].is_null()), (Some(true), true));
    assert_eq!(s.execute("multicam.audioFollowsVideo", json!({})).unwrap()["enabled"], true);
}

/// Process CPU time in seconds (user + system), for the perf test.
fn process_cpu() -> f64 {
    let out = Command::new("ps").args(["-o", "cputime=", "-p", &std::process::id().to_string()]).output().ok();
    let txt = out.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
    // [[dd-]hh:]mm:ss(.ss)
    txt.split(':').fold(0.0, |acc, p| acc * 60.0 + p.trim().parse::<f64>().unwrap_or(0.0))
}

/// Multi-Camera view cost: a 2×2 grid of four 1080p H.264 angles at ¼ scale per cell, played
/// sequentially, against the program (one angle at ½ scale). Run with
/// `cargo test --release -p filmcraft-engine --lib multicam_tests::perf -- --ignored --nocapture`.
#[test]
#[ignore]
fn perf_grid_of_four_1080p_angles() {
    let Some(ffmpeg) = filmcraft_testkit::ffmpeg_or_skip("multicam perf") else { return };
    let dir = filmcraft_testkit::fixtures_dir("multicam");
    let srcs = ["testsrc2", "smptehdbars", "mandelbrot", "rgbtestsrc"];
    let files: Vec<PathBuf> = srcs
        .iter()
        .map(|src| {
            filmcraft_testkit::fixtures::generate(&dir.join(format!("perf-{src}.mp4")), |tmp| {
                let v = format!("{src}=s=1920x1080:r=24");
                ff(
                    &ffmpeg,
                    &["-f", "lavfi", "-i", &v, "-t", "4", "-c:v", "libx264", "-preset", "veryfast", "-g", "48", "-pix_fmt", "yuv420p", &tmp.to_string_lossy()],
                )
            })
            .expect("fixture")
        })
        .collect();
    // a fresh session (empty decoder caches) per measurement
    let setup = || {
        let mut s = Session::default();
        let refs: Vec<&Path> = files.iter().map(|p| p.as_path()).collect();
        let items = import(&mut s, &refs);
        let r = on_items(&mut s, "clip.createMulticam", &items, json!({"method": "in"})).unwrap();
        (s, ItemId(r["sequence"].as_u64().unwrap()))
    };
    let rate = FrameRate::FPS_24;
    let frames = 72;
    let (s, src) = setup();
    let provider = s.media.provider(s.project.clone(), s.services.clone());
    let q = s.project.sequence(src).unwrap().clone();
    let t0 = std::time::Instant::now();
    for f in 0..frames {
        let opts = filmcraft_render::RenderOptions { scale: 0.5, ..Default::default() };
        let _ = filmcraft_render::multicam::render_angle(&s.project, &q, 0, rate.tick_of(f), opts, &provider);
    }
    let one_ms = t0.elapsed().as_secs_f64() * 1000.0 / frames as f64;
    let (s, src) = setup();
    let provider = s.media.provider(s.project.clone(), s.services.clone());
    let cpu0 = crate::multicam_tests::process_cpu();
    let t0 = std::time::Instant::now();
    for f in 0..frames {
        let (g, _) = filmcraft_render::multicam::render_grid(&s.project, src, rate.tick_of(f), 0.25, &provider).unwrap();
        assert_eq!((g.w, g.h), (960, 540));
    }
    let grid_ms = t0.elapsed().as_secs_f64() * 1000.0 / frames as f64;
    let grid_cpu = (crate::multicam_tests::process_cpu() - cpu0) * 1000.0 / frames as f64;
    eprintln!(
        "Multi-Camera grid (4 × 1080p H.264, ¼-scale cells): {grid_ms:.1} ms/frame wall, {grid_cpu:.1} ms/frame CPU; one angle at ½ scale: {one_ms:.1} ms/frame wall (24 fps budget 41.7 ms)"
    );
}

/// Clip ▸ Multi-Camera ▸ Enable / Flatten were enabled for any selection and then failed when
/// chosen with plain clips selected. They are enabled when the selection holds what they work on:
/// a nested sequence clip (Enable), an enabled multi-camera clip (Flatten). Naming the clips still
/// works with nothing selected.
#[test]
fn multicam_menu_items_are_enabled_only_for_clips_they_work_on() {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let first = s.active_sequence().unwrap().video_tracks[0].items[0].id;
    s.execute("timeline.select", json!({"clips": [first.0]})).unwrap();
    assert!(!s.is_enabled("clip.multicamEnable"), "a plain clip is not a nest");
    assert!(!s.is_enabled("clip.multicamFlatten"));
    s.execute("clip.nest", json!({"name": "Nest"})).unwrap();
    let nest = s.active_sequence().unwrap().all_tracks().flat_map(|t| &t.items).find(|i| s.project.sequence(i.item).is_some()).map(|i| i.id).unwrap();
    s.execute("timeline.select", json!({"clips": [nest.0]})).unwrap();
    assert!(s.is_enabled("clip.multicamEnable"), "a nested sequence clip can become multi-camera");
    assert!(!s.is_enabled("clip.multicamFlatten"), "not multi-camera yet");
    s.execute("clip.multicamEnable", json!({})).unwrap();
    assert!(s.is_enabled("clip.multicamFlatten"));
    // agents naming the clips do not depend on the selection
    s.execute("edit.deselectAll", json!({})).unwrap();
    assert!(!s.is_enabled("clip.multicamFlatten"));
    s.execute("clip.multicamFlatten", json!({"clips": [nest.0]})).unwrap();
    let q = s.active_sequence().unwrap();
    assert!(q.find_item(nest).is_none(), "flattened into the camera clips");
}

/// Synchronizing by audio against a long stereo reference clip works (#3554): the analysis read is
/// chunked, so a stereo read of more than 23 minutes stays under the audio buffer limit instead of
/// failing as "has no audio to synchronize by".
#[test]
fn audio_sync_against_a_long_stereo_clip() {
    let Some(ffmpeg) = filmcraft_testkit::ffmpeg_or_skip("long stereo sync") else { return };
    let dir = filmcraft_testkit::fixtures_dir("multicam");
    // 25 minutes of stereo pink noise (AAC, small), and a 20 s excerpt of it starting at 100 s
    let gen_clip = |name: &str, extra: &[&str]| {
        filmcraft_testkit::fixtures::generate(&dir.join(name), |tmp| {
            let t = tmp.to_string_lossy();
            let mut args = vec![
                "-f",
                "lavfi",
                "-i",
                "color=s=64x36:r=1:d=1500",
                "-f",
                "lavfi",
                "-i",
                "anoisesrc=d=1500:c=pink:r=48000:a=0.35:s=11,aformat=channel_layouts=stereo",
            ];
            args.extend_from_slice(extra);
            args.extend_from_slice(&["-c:v", "libx264", "-c:a", "aac", "-b:a", "32k", "-shortest", "-f", "mp4", &t]);
            ff(&ffmpeg, &args)
        })
    };
    let long = gen_clip("long_stereo.mp4", &["-t", "1500"]);
    let short = gen_clip("long_stereo_excerpt.mp4", &["-ss", "100", "-t", "20"]);
    // ffmpeg is there (the skip above): a fixture that cannot be generated is a failure, not a pass
    let (Some(long), Some(short)) = (long, short) else { panic!("ffmpeg could not generate the long stereo fixtures") };
    let mut s = Session::default();
    let items = import(&mut s, &[&long, &short]);
    let clips: Vec<_> = items.iter().map(|i| crate::sync::project_clip(&s.project, *i).unwrap()).collect();
    let a = crate::sync::anchors(&s, &clips, 0, &crate::sync::Method::Audio, Tick::ZERO).unwrap();
    // the excerpt's media 0 lines up with the long clip's media 100 s: the long clip starts 100 s earlier
    let dt = (a[1].anchor - a[0].anchor).0 as f64 / TICKS_PER_SECOND as f64;
    assert!((dt + 100.0).abs() < 0.05, "{dt}");
}
