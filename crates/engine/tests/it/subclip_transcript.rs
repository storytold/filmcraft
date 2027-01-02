//! Clips of a subclip show the transcript of the subclip's media item, through the commands an
//! editor uses: make the subclip, cut it into a sequence, read and edit by its words, save and
//! reopen.

use std::sync::Arc;

use craft_asr::transcribe::FixedTranscriber;
use filmcraft_engine::Session;
use filmcraft_project::{ItemId, ItemKind, TrackItem, Transcript, Word};
use filmcraft_time::{Tick, TimeRange};
use serde_json::{Value, json};

struct Setup {
    s: Session,
    media: ItemId,
    sub: ItemId,
    range: TimeRange,
}

/// The demo project with a fixed transcriber for its first A1 clip's media, and a subclip of that
/// media that starts after the first word and ends before the last one. Its In and Out sit in gaps
/// several frames wide, so a frame of rounding when it is placed doesn't move a word across them.
/// Nothing is transcribed yet.
fn setup() -> Setup {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let a = s.active_sequence().unwrap().audio_tracks[0].items[0].clone();
    let at = |x: f64| a.source_in + Tick::from_seconds_f64(x);
    let mut t = Transcript { language: "en".into(), ..Default::default() };
    for (text, x, y) in [("Hello", 0.2, 0.5), ("um", 0.6, 0.9), ("world.", 1.0, 1.4), ("Second", 2.6, 3.0), ("speaker", 3.0, 3.5), ("here.", 3.5, 4.0)] {
        t.words.push(Word::new(text, at(x), at(y)));
    }
    t.normalize();
    s.transcriber = Some(Arc::new(FixedTranscriber { transcript: filmcraft_engine::transcript::to_asr(t), id: "fixed".into() }));
    let media = a.item;
    s.execute("source.open", json!({"item": media.0})).unwrap();
    s.execute("project.setMarks", json!({"item": media.0, "in": at(0.55).0, "out": at(3.6).0})).unwrap();
    let sub = ItemId(s.execute("clip.makeSubclip", json!({})).unwrap()["item"].as_u64().unwrap());
    let Some(ItemKind::Subclip { range, .. }) = s.project.item(sub).map(|i| i.kind.clone()) else { panic!("clip.makeSubclip made no subclip") };
    Setup { s, media, sub, range }
}

/// Transcribe through the subclip, open a new sequence and cut the subclip into it, away from the
/// sequence start so sequence and media times differ.
fn cut_into_new_sequence(x: &mut Setup) -> TrackItem {
    x.s.execute("transcript.generate", json!({"items": [x.sub.0]})).unwrap();
    x.s.execute("file.newSequence", json!({})).unwrap();
    place_at_frame(&mut x.s, x.sub, 240);
    audio_clips(&x.s).into_iter().next().unwrap()
}

/// Place `item` on V1/A1 at sequence frame `frame`. Every placement on a frame rounds the item's
/// length to frames the same way.
fn place_at_frame(s: &mut Session, item: ItemId, frame: i64) {
    let time = Tick(s.sequence_rate().frame_duration().0 * frame);
    s.execute("timeline.place", json!({"item": item.0, "track": "V1", "audioTrack": "A1", "time": time.0})).unwrap();
}

fn audio_clips(s: &Session) -> Vec<TrackItem> {
    s.active_sequence().unwrap().audio_tracks[0].items.clone()
}

fn inspect_words(s: &mut Session) -> Vec<Value> {
    s.execute("transcript.inspect", json!({})).unwrap()["words"].as_array().unwrap().clone()
}

fn tick(v: &Value) -> Tick {
    Tick(v.as_i64().unwrap())
}

fn mid(a: Tick, b: Tick) -> Tick {
    Tick(a.0 + (b.0 - a.0) / 2)
}

/// Index in the media transcript of each word a clip plays: midpoint inside the clip's source range.
fn heard_through(s: &Session, media: ItemId, clip: &TrackItem) -> Vec<usize> {
    let end = clip.source_in + clip.duration;
    s.project.transcripts[&media].words.iter().enumerate().filter(|(_, w)| (clip.source_in..end).contains(&mid(w.start, w.end))).map(|(i, _)| i).collect()
}

#[test]
fn a_subclip_clip_shows_the_media_words_inside_its_range_at_sequence_times() {
    let mut x = setup();
    let clip = cut_into_new_sequence(&mut x);
    assert_eq!(clip.item, x.sub, "the clip refers to the subclip");
    assert!(x.s.project.transcripts.contains_key(&x.media), "transcribing a subclip transcribes its media");
    assert!(!x.s.project.transcripts.contains_key(&x.sub), "no second copy is stored under the subclip");

    let media_words = x.s.project.transcripts[&x.media].words.clone();
    let heard = heard_through(&x.s, x.media, &clip);
    assert!(!heard.is_empty() && heard.len() < media_words.len(), "the subclip holds some words and leaves others out: {heard:?}");
    let words = inspect_words(&mut x.s);
    for w in &words {
        assert_eq!(w["item"], x.media.0, "a word names the media item whose transcript holds it: {w}");
        assert_eq!(w["clip"], clip.id.0);
    }
    // A shown word maps back to the media word with its text that starts there (a start clamped
    // to the clip maps to the clip's first media frame).
    let matched: Vec<usize> = words
        .iter()
        .map(|w| {
            let start = tick(&w["start"]);
            let media_start = clip.source_in + (start - clip.start);
            media_words
                .iter()
                .position(|m| m.text == w["text"].as_str().unwrap() && m.start.max(clip.source_in) == media_start)
                .expect("a shown word is a media word")
        })
        .collect();
    assert_eq!(matched, heard, "exactly the words inside the clip's part of the subclip show");
    for &i in &matched {
        let m = &media_words[i];
        assert!(x.range.start <= mid(m.start, m.end) && mid(m.start, m.end) < x.range.end(), "a shown word lies inside the subclip");
    }
    for w in &words {
        let (start, end) = (tick(&w["start"]), tick(&w["end"]));
        assert!(clip.start <= start && end <= clip.end(), "a word is shown inside its clip: {w}");
    }
}

#[test]
fn every_clip_of_a_subclip_reads_the_same_media_words() {
    let mut x = setup();
    let first = cut_into_new_sequence(&mut x);
    place_at_frame(&mut x.s, x.sub, 720);
    let clips = audio_clips(&x.s);
    assert_eq!(clips.len(), 2);
    assert_eq!((clips[0].source_in, clips[0].duration), (clips[1].source_in, clips[1].duration), "both clips play the same media");
    let words = inspect_words(&mut x.s);
    let texts =
        |clip: &TrackItem| -> Vec<String> { words.iter().filter(|w| w["clip"] == clip.id.0).map(|w| w["text"].as_str().unwrap().to_string()).collect() };
    assert!(!texts(&first).is_empty());
    assert_eq!(texts(&clips[0]), texts(&clips[1]), "both clips of the subclip show the same words");
    let starts = |clip: &TrackItem| -> Vec<Tick> { words.iter().filter(|w| w["clip"] == clip.id.0).map(|w| tick(&w["start"]) - clip.start).collect() };
    assert_eq!(starts(&clips[0]), starts(&clips[1]), "at the same offsets into each clip");
}

#[test]
fn subclip_words_survive_save_and_reopen() {
    let mut x = setup();
    cut_into_new_sequence(&mut x);
    let before = inspect_words(&mut x.s);
    assert!(!before.is_empty());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("subclip-transcript.fcproj").to_string_lossy().to_string();
    x.s.execute("file.saveAs", json!({"path": path})).unwrap();

    let mut t = Session::default();
    t.execute("file.open", json!({"path": path})).unwrap();
    let sequence = x.s.state.active_sequence.unwrap();
    t.execute("sequence.open", json!({"item": sequence.0})).unwrap();
    let ItemKind::Subclip { parent, range, .. } = &t.project.item(x.sub).unwrap().kind else { panic!("the subclip reopens as a subclip") };
    assert_eq!((*parent, *range), (x.media, x.range));
    assert!(!t.project.transcripts.contains_key(&x.sub), "the reopened project still keeps one transcript, on the media");
    assert_eq!(inspect_words(&mut t), before, "the reopened sequence shows the same words at the same times");
}

#[test]
fn lift_and_extract_by_subclip_words_cut_those_words_frames() {
    let mut x = setup();
    let clip = cut_into_new_sequence(&mut x);
    let words = inspect_words(&mut x.s);
    // A word with a pause of more than a frame on each side, so cutting its frames (snapped
    // outward) leaves both neighbours whole.
    let frame = x.s.sequence_rate().frame_duration();
    let k = (1..words.len().saturating_sub(1))
        .find(|&k| tick(&words[k]["start"]) - tick(&words[k - 1]["end"]) > frame && tick(&words[k + 1]["start"]) - tick(&words[k]["end"]) > frame)
        .expect("a word with room on both sides");
    let (word, prev, next) = (&words[k], &words[k - 1], &words[k + 1]);
    let duration = x.s.active_sequence().unwrap().duration();

    let r = x.s.execute("transcript.lift", json!({"from": k})).unwrap();
    let cut = TimeRange::from_bounds(tick(&r["start"]), tick(&r["end"]));
    assert!(cut.start <= tick(&word["start"]) && tick(&word["end"]) <= cut.end(), "the cut holds the word");
    assert!(mid(tick(&prev["start"]), tick(&prev["end"])) < cut.start && cut.end() <= mid(tick(&next["start"]), tick(&next["end"])), "and not its neighbours");
    let clips = audio_clips(&x.s);
    assert!(clips.iter().all(|c| c.end() <= cut.start || cut.end() <= c.start), "nothing plays in the lifted frames");
    let left = clips.iter().find(|c| c.end() == cut.start).expect("the clip ends at the cut");
    let right = clips.iter().find(|c| c.start == cut.end()).expect("and resumes after it");
    assert_eq!(left.source_in, clip.source_in);
    assert_eq!(right.source_in - clip.source_in, cut.end() - clip.start, "media after the cut is where it was");
    assert_eq!(x.s.active_sequence().unwrap().duration(), duration, "lift keeps the sequence length");
    let after: Vec<Value> = inspect_words(&mut x.s);
    assert!(after.iter().all(|w| w["text"] != word["text"] || tick(&w["start"]) != tick(&word["start"])), "the lifted word is gone");
    assert_eq!(after.len(), words.len() - 1);

    x.s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(inspect_words(&mut x.s), words);
    let r = x.s.execute("transcript.extract", json!({"from": k})).unwrap();
    let cut = TimeRange::from_bounds(tick(&r["start"]), tick(&r["end"]));
    assert_eq!(x.s.active_sequence().unwrap().duration(), duration - cut.duration, "extract closes the gap");
    let after = inspect_words(&mut x.s);
    assert_eq!(after.len(), words.len() - 1);
    assert_eq!(after[k - 1], *prev, "words before the cut stay");
    assert_eq!(tick(&after[k]["start"]), tick(&next["start"]) - cut.duration, "words after the cut move up by its length");
    assert_eq!(after[k]["text"], next["text"]);
    let right = audio_clips(&x.s).into_iter().find(|c| c.start == cut.start).expect("the clip resumes at the cut");
    assert_eq!(right.source_in - clip.source_in, cut.end() - clip.start, "with the media after the extracted frames");
}
