use std::path::Path;

use filmcraft_project::{ItemKind, MediaRef, Project, Sequence};

use crate::MediaPool;
use crate::learn_demo::{CHECKPOINTS, learn_demo_in};

fn build(dir: &Path, checkpoint: &str) -> Project {
    learn_demo_in(&MediaPool::default(), dir, checkpoint).unwrap_or_else(|e| panic!("{checkpoint}: {e}"))
}

fn seq_of(p: &Project) -> Option<&Sequence> {
    p.items.keys().find_map(|i| p.sequence(*i))
}

fn timeline_clips(p: &Project) -> usize {
    p.items.keys().filter_map(|i| p.sequence(*i)).map(|q| q.all_tracks().map(|t| t.items.len()).sum::<usize>()).sum()
}

#[test]
fn each_checkpoint_builds() {
    let dir = tempfile::tempdir().unwrap();
    let mut last = 0;
    for cp in CHECKPOINTS {
        let p = build(dir.path(), cp);
        let n = timeline_clips(&p);
        // every later checkpoint keeps the earlier ones' results: the timeline never shrinks
        assert!(n >= last, "{cp}: {n} clips after {last}");
        last = n;
    }
    assert!(last > 0);
    assert!(learn_demo_in(&MediaPool::default(), dir.path(), "basic/nope").is_err());
}

#[test]
fn captions_checkpoint_has_speech_track() {
    let dir = tempfile::tempdir().unwrap();
    let before = build(dir.path(), "basic/overlay");
    let p = build(dir.path(), "basic/captions");
    let seq = seq_of(&p).unwrap();
    let speech = seq.audio_tracks.iter().flat_map(|t| &t.items).find(|c| p.item(c.item).is_some_and(|i| i.name.contains("Narration")));
    let speech = speech.expect("the narration is on an audio track");
    let caps = &seq.caption_tracks.first().expect("a caption track").captions;
    assert!(caps.len() >= 2, "one caption per spoken sentence");
    if crate::learn_demo::speech_available() {
        let samples = std::fs::read(dir.path().join("learn/demo/basic/captions/Narration.wav")).unwrap();
        assert!(samples[44..].iter().any(|b| *b != 0), "the narration is not silent");
    }
    // with speech or without (the fallback), the captions say the written script
    let texts: Vec<&str> = caps.iter().map(|c| c.text.as_str()).collect();
    assert_eq!(texts, crate::learn_demo::SCRIPT.to_vec());
    for c in caps {
        assert!(c.start >= speech.start && c.start < speech.start + speech.duration, "captions fall inside the speech");
    }
    let before_seq = seq_of(&before).unwrap();
    assert!(before_seq.caption_tracks.iter().all(|t| t.captions.is_empty()), "captions arrive with this checkpoint");
}

#[test]
fn keyframes_checkpoint_has_title_and_clips_on_timeline() {
    let dir = tempfile::tempdir().unwrap();
    let p = build(dir.path(), "basic/keyframes");
    let seq = seq_of(&p).unwrap();
    let has_title = seq.video_tracks.iter().flat_map(|t| &t.items).any(|c| c.graphic_layers().next().is_some());
    assert!(has_title, "a title on the timeline");
    assert!(seq.video_tracks.iter().flat_map(|t| &t.items).count() >= 3);
    let animated = seq.all_tracks().flat_map(|t| &t.items).flat_map(|c| &c.effects).any(|e| e.is_animated());
    assert!(animated, "some parameter has keyframes");
}

#[test]
fn demo_files_live_under_learn_dir() {
    let dir = tempfile::tempdir().unwrap();
    let p = build(dir.path(), "everything/full");
    let root = dir.path().join("learn").join("demo").join("everything").join("full");
    let mut files = 0;
    for i in p.items.values() {
        if let ItemKind::Media(m) = &i.kind
            && let MediaRef::File { path: f } = &m.media
        {
            files += 1;
            assert!(Path::new(f).starts_with(&root), "{f} is outside {}", root.display());
            assert!(Path::new(f).is_file(), "{f} was written");
        }
    }
    assert!(files >= 5, "speech, music, three effects and the overlay are files: {files}");
}

#[test]
fn checkpoint_is_deterministic() {
    let dir = tempfile::tempdir().unwrap();
    let files = |p: &Project| -> Vec<(String, Vec<u8>)> {
        p.items
            .values()
            .filter_map(|i| match &i.kind {
                ItemKind::Media(m) => match &m.media {
                    MediaRef::File { path } => Some((path.clone(), std::fs::read(path).unwrap())),
                    _ => None,
                },
                _ => None,
            })
            .collect()
    };
    let pa = build(dir.path(), "everything/full");
    let fa = files(&pa);
    let other = tempfile::tempdir().unwrap();
    let pb = build(other.path(), "everything/full");
    let fb = files(&pb);
    assert!(
        filmcraft_format::encode(&pa, true) == filmcraft_format::encode(&build(dir.path(), "everything/full"), true),
        "the same checkpoint gives the same project"
    );
    assert!(!fa.is_empty() && fa.len() == fb.len());
    for ((na, a), (nb, b)) in fa.iter().zip(&fb) {
        assert!(a == b, "{na} and {nb} differ between builds");
    }
}

#[test]
fn cut_removes_the_lead_in_from_every_track() {
    let dir = tempfile::tempdir().unwrap();
    let p = build(dir.path(), "basic/cut");
    let seq = seq_of(&p).unwrap();
    let lead_in = filmcraft_time::Tick::from_seconds_f64(crate::learn_demo::LEAD_IN);
    let clips: Vec<_> = seq.all_tracks().flat_map(|t| &t.items).collect();
    assert!(clips.len() >= 2, "the picture and the narration");
    for c in clips {
        assert!(c.source_in >= lead_in, "{} still shows the lead-in", c.name);
    }
}

#[test]
fn slow_motion_shot_follows_the_talk_on_v1() {
    let dir = tempfile::tempdir().unwrap();
    let p = build(dir.path(), "basic/speed");
    let seq = seq_of(&p).unwrap();
    let v1 = seq.video_tracks.first().unwrap();
    assert_eq!(v1.name, "Video 1");
    let slow = v1.items.iter().find(|c| c.speed < 1.0).expect("a slowed clip on V1");
    assert!(v1.items.iter().filter(|c| c.speed >= 1.0).all(|c| c.start + c.duration <= slow.start), "it comes after the talk");
}

/// `learn.openCheckpoint` replaces the open project: like `file.closeProject` it refuses to drop
/// unsaved changes unless `force` is given, and its result says whether the narration speaks.
#[test]
fn open_checkpoint_refuses_unsaved_changes_without_force() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = crate::Session { prefs_path: Some(dir.path().join("preferences.json")), ..crate::Session::default() };
    s.execute("file.openDemoProject", serde_json::json!({})).unwrap();
    let clip = s.active_sequence().unwrap().video_tracks[0].items[0].id;
    s.execute("timeline.select", serde_json::json!({"clips": [clip.0]})).unwrap();
    s.execute("edit.label.rose", serde_json::json!({})).unwrap();
    assert!(s.is_dirty());
    let epoch = s.document_epoch;
    let err = s.execute("learn.openCheckpoint", serde_json::json!({"checkpoint": "basic/start"}));
    assert!(err.is_err(), "unsaved changes are not discarded silently");
    assert_eq!(s.document_epoch, epoch, "the user's project is still open");
    assert!(s.is_dirty());
    let r = s.execute("learn.openCheckpoint", serde_json::json!({"checkpoint": "basic/start", "force": true})).unwrap();
    assert_ne!(s.document_epoch, epoch);
    assert_eq!(r["speech"], serde_json::json!(crate::learn_demo::speech_available()), "a quiet narration is reported");
    assert!(crate::command_specs().iter().find(|c| c.id == "learn.openCheckpoint").unwrap().menu.is_empty(), "not in the menus or palette");
}
