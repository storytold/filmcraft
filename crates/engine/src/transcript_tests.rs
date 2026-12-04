use std::sync::Arc;

use serde_json::json;

use crate::Session;
use filmcraft_project::{ItemId, Transcript, Word};
use filmcraft_speech::FixedTranscriber;
use filmcraft_time::Tick;

/// The demo project with a fake transcriber whose transcript fits the first A1 clip's media:
/// "Hello um world." (Speaker 1), a 1.2 s pause, "Second speaker here." (Speaker 2).
fn session() -> (Session, ItemId, Tick) {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let q = s.active_sequence().unwrap();
    let a = &q.audio_tracks[0].items[0];
    let (item, sin) = (a.item, a.source_in);
    let sec = |x: f64| sin + Tick::from_seconds_f64(x);
    let mut t = Transcript { language: "en".into(), ..Default::default() };
    for (text, a, b, sp) in
        [("Hello", 0.2, 0.5, 0), ("um", 0.6, 0.9, 0), ("world.", 1.0, 1.4, 0), ("Second", 2.6, 3.0, 1), ("speaker", 3.0, 3.5, 1), ("here.", 3.5, 4.0, 1)]
    {
        let mut w = Word::new(text, sec(a), sec(b));
        w.speaker = Some(sp);
        t.words.push(w);
    }
    t.normalize();
    s.transcriber = Some(Arc::new(FixedTranscriber { transcript: t, id: "fixed".into() }));
    let start = a_start(&s);
    (s, item, start)
}

fn a_start(s: &Session) -> Tick {
    s.active_sequence().unwrap().audio_tracks[0].items[0].start
}

fn words(s: &mut Session) -> Vec<String> {
    let r = s.execute("transcript.inspect", json!({})).unwrap();
    r["words"].as_array().unwrap().iter().map(|w| w["text"].as_str().unwrap().to_string()).collect()
}

#[test]
fn generate_inspect_search_and_rename() {
    let (mut s, item, start) = session();
    assert!(s.execute("transcript.select", json!({"from": 0})).is_err(), "disabled before transcribing");
    let r = s.execute("transcript.generate", json!({"items": [item.0]})).unwrap();
    assert_eq!(r["items"][0]["words"], 6, "{r}");
    assert_eq!(r["items"][0]["source"], "fixed");
    assert_eq!(s.project.transcripts[&item].words.len(), 6);

    let r = s.execute("transcript.inspect", json!({})).unwrap();
    assert_eq!(words(&mut s), ["Hello", "um", "world.", "Second", "speaker", "here."]);
    assert_eq!(r["words"][0]["start"].as_i64().unwrap(), (start + Tick::from_seconds_f64(0.2)).0, "mapped to sequence time");
    assert_eq!(r["paragraphs"].as_array().unwrap().len(), 2, "speaker change splits paragraphs: {}", r["paragraphs"]);
    assert_eq!(r["speakers"], json!(["Speaker 1", "Speaker 2"]));

    let r = s.execute("transcript.search", json!({"query": "second spea"})).unwrap();
    assert_eq!(r["matches"], json!([{"from": 3, "to": 4, "start": r["matches"][0]["start"], "end": r["matches"][0]["end"]}]));

    s.execute("transcript.renameSpeaker", json!({"speaker": "Speaker 2", "name": "Ann"})).unwrap();
    let r = s.execute("transcript.inspect", json!({})).unwrap();
    assert_eq!(r["words"][3]["speaker"], "Ann");
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(s.project.transcripts[&item].speakers[1].name, "Speaker 2");
    s.execute("transcript.renameSpeaker", json!({"speaker": 0, "item": item.0, "name": "Bo"})).unwrap();
    assert_eq!(s.project.transcripts[&item].speakers[0].name, "Bo");
    assert!(s.execute("transcript.renameSpeaker", json!({"speaker": "Nobody", "name": "X"})).is_err());

    // transcribing is one undo step
    s.execute("edit.undo", json!({})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    assert!(s.project.transcripts.is_empty());
}

#[test]
fn select_extract_and_lift_by_words() {
    let (mut s, item, _) = session();
    s.execute("transcript.generate", json!({"items": [item.0]})).unwrap();
    let rate = s.sequence_rate();
    let before = s.active_sequence().unwrap().duration();

    let r = s.execute("transcript.select", json!({"from": 3, "to": 5})).unwrap();
    let (a, b) = (Tick(r["start"].as_i64().unwrap()), Tick(r["end"].as_i64().unwrap()));
    let q = s.active_sequence().unwrap();
    assert_eq!(q.mark_in, Some(a));
    assert_eq!(q.mark_out, Some(b - rate.frame_duration()), "Out is the last frame inside");
    assert_eq!(rate.snap(a), a, "frame aligned");
    assert_eq!(s.playhead(), a);

    // Extract "um": the sequence gets shorter by the word's frames and the word is gone
    let r = s.execute("transcript.extract", json!({"from": 1})).unwrap();
    let cut = Tick(r["end"].as_i64().unwrap()) - Tick(r["start"].as_i64().unwrap());
    assert!(cut > Tick::ZERO);
    assert_eq!(s.active_sequence().unwrap().duration(), before - cut);
    assert!(!words(&mut s).contains(&"um".to_string()), "{:?}", words(&mut s));
    s.active_sequence().unwrap().check().unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(s.active_sequence().unwrap().duration(), before);

    // Lift leaves a gap: same duration, word gone
    s.execute("transcript.lift", json!({"from": 1, "to": 1})).unwrap();
    assert_eq!(s.active_sequence().unwrap().duration(), before);
    assert_eq!(words(&mut s), ["Hello", "world.", "Second", "speaker", "here."]);
    assert!(s.execute("transcript.extract", json!({"from": 99})).is_err());
}

#[test]
fn cut_copy_and_paste_text_moves_the_words() {
    let (mut s, item, _) = session();
    assert!(s.execute("transcript.paste", json!({})).is_err(), "nothing cut or copied yet");
    s.execute("transcript.generate", json!({"items": [item.0]})).unwrap();
    let before = s.active_sequence().unwrap().duration();

    // cut "Second speaker here." and paste it before "Hello": the words move, nothing is lost
    let r = s.execute("transcript.extract", json!({"from": 3, "to": 5})).unwrap();
    assert!(r["copied"].as_u64().unwrap() > 0, "the cut is on the clipboard: {r}");
    assert_eq!(words(&mut s), ["Hello", "um", "world."]);
    let cut = before - s.active_sequence().unwrap().duration();
    s.execute("transcript.paste", json!({"at": 0})).unwrap();
    assert_eq!(words(&mut s), ["Second", "speaker", "here.", "Hello", "um", "world."]);
    assert_eq!(s.active_sequence().unwrap().duration(), before);
    s.active_sequence().unwrap().check().unwrap();

    // copy leaves the sequence as it is; paste after the last word
    let r = s.execute("transcript.copy", json!({"from": 0})).unwrap();
    assert!(r["copied"].as_u64().unwrap() > 0, "{r}");
    assert_eq!(words(&mut s).len(), 6);
    assert_eq!(s.active_sequence().unwrap().duration(), before);
    s.execute("transcript.paste", json!({"at": 6})).unwrap();
    assert_eq!(words(&mut s), ["Second", "speaker", "here.", "Hello", "um", "world.", "Second"]);
    assert!(s.active_sequence().unwrap().duration() > before);
    s.active_sequence().unwrap().check().unwrap();
    // one undo takes the paste back; copying was not an edit, so the next undo is the first paste
    assert_eq!(s.execute("edit.undo", json!({})).unwrap()["undone"], "Paste Insert");
    assert_eq!(words(&mut s).len(), 6);
    assert_eq!(s.execute("edit.undo", json!({})).unwrap()["undone"], "Paste Insert");
    assert_eq!(words(&mut s), ["Hello", "um", "world."]);
    s.execute("edit.redo", json!({})).unwrap();
    assert_eq!(words(&mut s).len(), 6);

    // a lift is on the clipboard too, and overwrite puts it back where it was
    let r = s.execute("transcript.lift", json!({"from": 1, "to": 2})).unwrap();
    assert!(r["copied"].as_u64().unwrap() > 0, "{r}");
    assert_eq!(words(&mut s), ["Second", "Hello", "um", "world."]);
    s.execute("transcript.paste", json!({"mode": "overwrite"})).unwrap();
    assert_eq!(words(&mut s), ["Second", "speaker", "here.", "Hello", "um", "world."]);
    assert_eq!(s.active_sequence().unwrap().duration(), before);

    assert!(s.execute("transcript.paste", json!({"at": 99})).is_err());
    assert!(s.execute("transcript.paste", json!({"mode": "sideways"})).is_err());
    assert!(cut > Tick::from_seconds_f64(1.0));
}

#[test]
fn remove_search_results_by_extract_and_lift() {
    let (mut s, item, _) = session();
    s.execute("transcript.generate", json!({"items": [item.0]})).unwrap();
    let before = s.active_sequence().unwrap().duration();
    assert!(s.execute("transcript.removeMatches", json!({"query": " "})).is_err(), "a query is required");
    let r = s.execute("transcript.removeMatches", json!({"query": "nothing like this"})).unwrap();
    assert_eq!(r["removed"], 0, "{r}");

    // extract: every result is cut out in one undo step (the last query word may be a prefix)
    let r = s.execute("transcript.removeMatches", json!({"query": "S", "matchCase": true})).unwrap();
    assert_eq!(r["removed"], 1, "capitals count when asked: {r}");
    s.execute("edit.undo", json!({})).unwrap();
    let r = s.execute("transcript.removeMatches", json!({"query": "s"})).unwrap();
    assert_eq!(r["removed"], 2, "Second and speaker: {r}");
    assert_eq!(words(&mut s), ["Hello", "um", "world.", "here."]);
    assert!(s.active_sequence().unwrap().duration() < before - Tick::from_seconds_f64(0.8));
    s.active_sequence().unwrap().check().unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(words(&mut s).len(), 6);
    assert_eq!(s.active_sequence().unwrap().duration(), before);

    // `at`: only the result that starts at that word
    let r = s.execute("transcript.removeMatches", json!({"query": "s", "at": [4]})).unwrap();
    assert_eq!(r["removed"], 1, "{r}");
    assert_eq!(words(&mut s), ["Hello", "um", "world.", "Second", "here."]);

    // lift: the words go, nothing moves
    let now = s.active_sequence().unwrap().duration();
    let r = s.execute("transcript.removeMatches", json!({"query": "hello um", "mode": "lift"})).unwrap();
    assert_eq!(r["removed"], 1, "{r}");
    assert_eq!(s.active_sequence().unwrap().duration(), now);
    assert_eq!(words(&mut s), ["world.", "Second", "here."]);
    assert!(s.execute("transcript.removeMatches", json!({"query": "here", "mode": "sideways"})).is_err());
}

#[test]
fn remove_fillers_pauses_and_create_captions() {
    let (mut s, item, _) = session();
    s.execute("transcript.generate", json!({"items": [item.0]})).unwrap();
    let before = s.active_sequence().unwrap().duration();
    let r = s.execute("transcript.removeFillers", json!({})).unwrap();
    assert_eq!(r["removed"], 1, "{r}");
    assert!(!words(&mut s).contains(&"um".to_string()));
    let r = s.execute("transcript.removePauses", json!({"minSeconds": 1.0, "keepSeconds": 0.1})).unwrap();
    assert_eq!(r["removed"], 1, "{r}");
    let after = s.active_sequence().unwrap().duration();
    assert!(after < before - Tick::from_seconds_f64(1.0), "the pause and the filler are gone");
    assert_eq!(words(&mut s).len(), 5);
    s.active_sequence().unwrap().check().unwrap();

    let r = s.execute("transcript.createCaptions", json!({"maxChars": 32})).unwrap();
    assert_eq!(r["captions"], 2, "one caption per speaker: {r}");
    let q = s.active_sequence().unwrap();
    let tr = &q.caption_tracks[0];
    assert_eq!(tr.captions[0].text, "Hello world.");
    assert_eq!(tr.captions[1].speaker.as_deref(), Some("Speaker 2"));
    q.check().unwrap();
}

#[test]
fn set_delete_and_models() {
    let (mut s, item, _) = session();
    let t = json!({"language": "en", "words": [
        {"text": "b", "start": 2000, "end": 3000, "speaker": 1},
        {"text": "a", "start": 0, "end": 1000},
    ]});
    let r = s.execute("transcript.set", json!({"item": item.0, "transcript": t})).unwrap();
    assert_eq!(r["words"], 2);
    let tr = &s.project.transcripts[&item];
    assert_eq!(tr.words[0].text, "a", "normalized: sorted");
    assert_eq!(tr.speakers.len(), 2, "missing speaker labels added");
    assert_eq!(tr.source, "imported");
    assert!(s.execute("transcript.set", json!({"item": 999_999, "transcript": {}})).is_err());
    assert!(s.execute("transcript.set", json!({"item": item.0, "transcript": {"words": 3}})).is_err());

    // survives save/load
    let bytes = filmcraft_format::encode(&s.project, true);
    let back = filmcraft_format::decode(&bytes).unwrap();
    assert_eq!(back.project.transcripts[&item].words.len(), 2);

    s.execute("transcript.delete", json!({"items": [item.0]})).unwrap();
    assert!(s.project.transcripts.is_empty());
    assert!(s.execute("transcript.delete", json!({})).is_err());

    let m = s.execute("transcript.models", json!({})).unwrap();
    assert_eq!(m["available"], filmcraft_speech::available());
    assert!(m["models"].as_array().unwrap().iter().any(|x| x["id"] == "whisper-base"));
}

#[test]
fn generate_without_a_transcriber() {
    let (mut s, item, _) = session();
    s.transcriber = None;
    let e = s.execute("transcript.generate", json!({"items": [item.0], "model": "nope"})).unwrap_err().to_string();
    // a build without speech-to-text says that first: the command is disabled (#97)
    let why = if filmcraft_speech::available() { "unknown speech model" } else { "not available in this build" };
    assert!(e.contains(why), "{e}");
    if !filmcraft_speech::available() {
        assert!(!s.is_enabled("sequence.transcribe"), "Transcribe Sequence follows transcript.generate");
        let e = s.execute("transcript.generate", json!({"items": [item.0]})).unwrap_err().to_string();
        assert!(e.contains("whisper") && e.contains("not available"), "{e}");
        #[cfg(not(feature = "speech-download"))]
        assert!(s.execute("transcript.downloadModel", json!({})).unwrap_err().to_string().contains("not available"));
    }
    // defaults to the media of the open sequence's audio clips
    s.transcriber = Some(Arc::new(FixedTranscriber { transcript: Transcript::default(), id: "empty".into() }));
    assert!(s.is_enabled("sequence.transcribe"), "an installed recogniser enables Transcribe Sequence");
    let r = s.execute("transcript.generate", json!({})).unwrap();
    assert!(r["items"].as_array().unwrap().len() >= 2, "{r}");
}
