//! A background job whose thread can't start ends at once as failed, with the reason, wherever a
//! job is started: `jobs.list` gives it finished with that error, the header stops counting it as
//! running, and the lists of pending results that wait on it let go of it, applying nothing.

use std::sync::atomic::Ordering;

use filmcraft_media::DemoScene;
use filmcraft_time::Tick;
use serde_json::{Value, json};

use crate::Session;
use crate::export_tools::REFUSE_NEXT_SPAWN;
use crate::media_test_util::{make_movie, session_with, tmp_dir};

fn demo() -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s
}

/// Run `cmd` with the next job thread refused. The command fails, and the one job it listed is
/// over, failed with the reason the command gave; the job as `jobs.list` gives it.
fn refused(s: &mut Session, cmd: &str, params: Value) -> Value {
    let before = s.jobs.len();
    REFUSE_NEXT_SPAWN.set(true);
    let e = s.execute(cmd, params).expect_err("the job's thread was refused").to_string();
    let listed = s.execute("jobs.list", json!({})).unwrap();
    let new = &listed.as_array().unwrap()[before..];
    assert_eq!(new.len(), 1, "{cmd} listed one job: {listed}");
    let job = new[0].clone();
    assert_eq!(job["finished"], json!(true), "{job}");
    let why = job["result"]["error"].as_str().unwrap_or_else(|| panic!("the job failed: {job}"));
    assert!(e.contains(why), "{cmd} fails with the job's reason: {e} / {job}");
    // what the header reads
    assert!(s.jobs[before].progress.finished.load(Ordering::Relaxed), "{job}");
    job
}

#[test]
fn a_proxy_job_whose_thread_is_refused_fails_and_attaches_nothing() {
    let root = tmp_dir("spawn-refused-proxies");
    let a = root.join("a.mov");
    make_movie(&a, DemoScene::Aurora, 64, 36, 6);
    let (mut s, items, _) = session_with(&[&a]);
    refused(&mut s, "media.createProxies", json!({"items": [items[0].0]}));
    crate::proxies::poll(&mut s);
    assert!(s.media_jobs.is_empty(), "the job left the pending list");
    assert_eq!(s.project.item(items[0]).unwrap().as_media().unwrap().proxy, None, "nothing was attached");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn an_export_whose_thread_is_refused_fails() {
    let mut s = demo();
    let root = tmp_dir("spawn-refused-export");
    refused(&mut s, "file.exportMedia", json!({"path": root.join("out.mov").to_string_lossy(), "format": "mjpeg"}));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_preview_render_whose_thread_is_refused_fails() {
    let mut s = demo();
    let root = tmp_dir("spawn-refused-previews");
    s.previews.set_dir(Some(root.clone()));
    refused(&mut s, "sequence.renderInToOut", json!({}));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn an_audio_preview_render_whose_thread_is_refused_fails() {
    let mut s = demo();
    let root = tmp_dir("spawn-refused-audio-previews");
    s.previews.set_dir(Some(root.clone()));
    refused(&mut s, "sequence.renderAudio", json!({}));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_project_manager_job_whose_thread_is_refused_fails() {
    let mut s = demo();
    let root = tmp_dir("spawn-refused-project-manager");
    refused(&mut s, "file.projectManager", json!({"destination": root.join("Collected").to_string_lossy()}));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn scene_detection_whose_thread_is_refused_fails_and_applies_nothing() {
    let mut s = demo();
    let clip = s.active_sequence().unwrap().video_tracks[0].items[0].id;
    s.execute("timeline.select", json!({"clips": [clip.0]})).unwrap();
    let undo = s.history.undo.len();
    refused(&mut s, "clip.sceneEditDetection", json!({}));
    crate::scene_detect::poll(&mut s);
    assert!(s.scene_jobs.is_empty(), "the job left the pending list");
    assert_eq!(s.history.undo.len(), undo, "nothing was applied");
}

#[test]
fn mask_tracking_whose_thread_is_refused_fails_and_writes_no_keyframe() {
    let mut s = demo();
    let it = s.active_sequence().unwrap().video_tracks[0].items[0].clone();
    s.set_playhead(it.start + Tick(it.duration.0 / 2));
    s.state.selection = vec![it.id];
    s.execute("masks.add", json!({"effect": "opacity", "shape": "ellipse"})).unwrap();
    let undo = s.history.undo.len();
    refused(&mut s, "masks.track", json!({"direction": "forward"}));
    crate::masks::poll(&mut s);
    assert!(s.mask_jobs.is_empty(), "the job left the pending list");
    assert_eq!(s.history.undo.len(), undo, "no keyframe was written");
}

/// Text to speech, as the other jobs `narration::spawn` starts (voice and speech-model downloads,
/// background transcription).
#[test]
fn speech_synthesis_whose_thread_is_refused_fails() {
    let mut s = Session::default();
    refused(&mut s, "tts.render", json!({"text": "Never spoken.", "voice": "basic-male"}));
}

/// Opening a project reads anew, in a job, the files whose proxies need it. The open itself
/// succeeds; the job fails, and the reads it would have landed stop being waited for.
#[test]
fn a_read_anew_whose_thread_is_refused_fails() {
    let root = tmp_dir("spawn-refused-read-anew");
    let (a, proxy) = (root.join("a.mov"), root.join("proxy.mp4"));
    make_movie(&a, DemoScene::Aurora, 320, 180, 12);
    make_movie(&proxy, DemoScene::Plasma, 80, 45, 12);
    let (mut s, items, _) = session_with(&[&a]);
    s.execute("media.attachProxies", json!({"item": items[0].0, "path": proxy.to_string_lossy()})).unwrap();
    let saved = root.join("p.fcproj").to_string_lossy().into_owned();
    s.execute("file.saveAs", json!({"path": saved})).unwrap();
    // dated anew since the save: the open reads the file anew
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(2);
    std::fs::File::options().write(true).open(&a).unwrap().set_modified(later).unwrap();
    let mut t = Session::default();
    REFUSE_NEXT_SPAWN.set(true);
    t.execute("file.open", json!({"path": saved})).unwrap();
    let job = t.jobs.last().expect("the open started a read anew").to_json();
    assert_eq!(job["finished"], json!(true), "{job}");
    assert!(job["result"]["error"].is_string(), "{job}");
    t.poll_reads();
    assert!(t.pending_reads.is_empty(), "the job left the pending list");
    let _ = std::fs::remove_dir_all(&root);
}

/// #6811: a command that waited for its job fails when the job did.
#[test]
fn a_waited_quick_export_that_fails_is_an_error() {
    let mut s = demo();
    let root = tmp_dir("waited-export-fails");
    let file = root.join("not-a-folder");
    std::fs::write(&file, b"x").unwrap();
    let r = s.execute("export.quick", json!({"path": file.join("out.mov").to_string_lossy(), "wait": true}));
    let e = r.expect_err("nothing was written").to_string();
    assert!(e.contains("failed"), "{e}");
    let _ = std::fs::remove_dir_all(&root);
}
