//! A background job whose thread can't start ends at once as failed, with the reason, wherever a
//! job is started: `jobs.list` gives it finished with that error, the header stops counting it as
//! running, and the lists of pending results that wait on it let go of it, applying nothing.

use std::sync::atomic::Ordering;

use filmcraft_media::DemoScene;
use serde_json::{Value, json};

use crate::Session;
use crate::export_tools::REFUSE_NEXT_SPAWN;
use crate::media_test_util::{make_movie, session_with, tmp_dir};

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
