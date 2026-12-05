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
    assert!(crate::learn_demo::speech_available(), "the built-in voice speaks the narration");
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
    let a = filmcraft_format::encode(&build(dir.path(), "everything/full"), true);
    let b = filmcraft_format::encode(&build(dir.path(), "everything/full"), true);
    assert!(a == b, "the same checkpoint gives the same project");
}
