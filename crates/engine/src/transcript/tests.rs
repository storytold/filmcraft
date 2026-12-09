//! The transcript's own edits: text, speakers, paragraphs, review lists, files and the source view.

use std::sync::Arc;

use serde_json::{Value, json};

use crate::Session;
use craft_asr::transcribe::FixedTranscriber;
use filmcraft_project::{ItemId, Transcript, Word};
use filmcraft_time::Tick;

/// The demo project with the first A1 clip transcribed: "Hello um world." (Speaker 1), a 1.2 s
/// pause, "Second speaker here." (Speaker 2).
fn session() -> (Session, ItemId) {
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
    s.transcriber = Some(Arc::new(FixedTranscriber { transcript: crate::transcript::to_asr(t), id: "fixed".into() }));
    s.execute("transcript.generate", json!({"items": [item.0]})).unwrap();
    (s, item)
}

fn inspect(s: &mut Session) -> Value {
    s.execute("transcript.inspect", json!({})).unwrap()
}

fn texts(v: &Value) -> Vec<String> {
    v["words"].as_array().unwrap().iter().map(|w| w["text"].as_str().unwrap().to_string()).collect()
}

fn paragraphs(v: &Value) -> Vec<(String, String)> {
    v["paragraphs"].as_array().unwrap().iter().map(|p| (p["speaker"].as_str().unwrap_or("").to_string(), p["text"].as_str().unwrap().to_string())).collect()
}

fn temp(name: &str) -> String {
    let dir = std::env::temp_dir().join(format!("fc-transcript-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name).to_string_lossy().to_string()
}

#[test]
fn correcting_text_changes_the_words_and_nothing_on_the_timeline() {
    let (mut s, item) = session();
    let before = inspect(&mut s);
    let sequence = s.active_sequence().unwrap().clone();

    // one word for one: the word keeps its time
    s.execute("transcript.editText", json!({"from": 2, "text": "World!"})).unwrap();
    let v = inspect(&mut s);
    assert_eq!(texts(&v)[2], "World!");
    assert_eq!(v["words"][2]["start"], before["words"][2]["start"]);
    assert_eq!(v["words"][2]["end"], before["words"][2]["end"]);

    // two words become three: they share the time the two took
    let r = s.execute("transcript.editText", json!({"from": 3, "to": 4, "text": "The second speaker"})).unwrap();
    assert_eq!(r["words"], 3);
    let v = inspect(&mut s);
    assert_eq!(texts(&v), ["Hello", "um", "World!", "The", "second", "speaker", "here."]);
    // the kept words keep their times; the added one sits just before the word it was typed at,
    // and the pause before it is still a pause
    assert_eq!(v["words"][4]["start"], before["words"][3]["start"]);
    assert_eq!(v["words"][5]["end"], before["words"][4]["end"]);
    assert_eq!(v["words"][3]["end"], before["words"][3]["start"]);
    let pause = v["words"][3]["start"].as_i64().unwrap() - v["words"][2]["end"].as_i64().unwrap();
    assert!(pause > Tick::from_seconds_f64(0.9).0, "{pause}");
    assert_eq!(v["words"][5]["speaker"], "Speaker 2");
    assert_eq!(*s.active_sequence().unwrap(), sequence, "the timeline is untouched");

    // an empty text takes the word out of the transcript (not out of the cut)
    s.execute("transcript.editText", json!({"from": 1, "text": ""})).unwrap();
    assert_eq!(texts(&inspect(&mut s)), ["Hello", "World!", "The", "second", "speaker", "here."]);
    assert_eq!(*s.active_sequence().unwrap(), sequence);

    // by the clip's own word indices (the source view)
    s.execute("transcript.editText", json!({"item": item.0, "from": 0, "to": 1, "text": "Hello, world!"})).unwrap();
    assert_eq!(s.project.transcripts[&item].words[1].text, "world!");

    // one undo step each
    for _ in 0..4 {
        s.execute("edit.undo", json!({})).unwrap();
    }
    assert_eq!(inspect(&mut s)["words"], before["words"]);
    assert!(s.execute("transcript.editText", json!({"from": 99, "text": "x"})).is_err());
    assert!(s.execute("transcript.editText", json!({"from": 0})).is_err(), "the text is required");
}

#[test]
fn a_correction_across_a_cut_goes_to_each_clip() {
    let (mut s, item) = session();
    // cut the clip in the pause between the two speakers
    let cut = inspect(&mut s)["words"][3]["start"].as_i64().unwrap() - Tick::from_seconds_f64(0.5).0;
    s.execute("sequence.addEditAllTracks", json!({"time": cut})).unwrap();
    let v = inspect(&mut s);
    assert_ne!(v["words"][2]["clip"], v["words"][3]["clip"], "two clips now: {v}");
    s.execute("transcript.editText", json!({"from": 2, "to": 4, "text": "world, said the Second good speaker"})).unwrap();
    let v = inspect(&mut s);
    assert_eq!(texts(&v), ["Hello", "um", "world,", "said", "the", "Second", "good", "speaker", "here."]);
    // the words added after "world," stay in the first clip, the one before "speaker" in the second
    assert_eq!(v["words"][4]["clip"], v["words"][2]["clip"]);
    assert_eq!(v["words"][6]["clip"], v["words"][5]["clip"]);
    s.project.transcripts[&item].check().unwrap();
}

#[test]
fn find_and_replace() {
    let (mut s, _) = session();
    s.execute("transcript.editText", json!({"from": 0, "text": "Speakers,"})).unwrap();
    let r = s.execute("transcript.search", json!({"query": "speaker"})).unwrap();
    assert_eq!(r["matches"].as_array().unwrap().len(), 2, "a word is found by its start");
    let r = s.execute("transcript.search", json!({"query": "speaker", "wholeWord": true})).unwrap();
    assert_eq!(r["matches"].as_array().unwrap().len(), 1);
    let r = s.execute("transcript.search", json!({"query": "Speaker", "matchCase": true})).unwrap();
    assert_eq!(r["matches"].as_array().unwrap().len(), 1, "{r}");

    // one result: what the match did not cover stays ("s,")
    let r = s.execute("transcript.replace", json!({"query": "speaker", "with": "Guest", "index": 0})).unwrap();
    assert_eq!((r["replaced"].as_u64(), r["results"].as_u64()), (Some(1), Some(2)));
    assert_eq!(texts(&inspect(&mut s))[0], "Guests,");
    // every result, with more words than it replaces
    let r = s.execute("transcript.replace", json!({"query": "second speaker", "with": "next one up"})).unwrap();
    assert_eq!(r["replaced"], 1);
    assert_eq!(texts(&inspect(&mut s)), ["Guests,", "um", "world.", "next", "one", "up", "here."]);
    let r = s.execute("transcript.replace", json!({"query": "missing", "with": "x"})).unwrap();
    assert_eq!(r["replaced"], 0);
    assert!(s.execute("transcript.replace", json!({"query": "um", "with": "x", "index": 5})).is_err());
    // an empty replacement removes the word
    s.execute("transcript.replace", json!({"query": "um", "with": ""})).unwrap();
    assert_eq!(texts(&inspect(&mut s)).len(), 6);
}

#[test]
fn speakers_are_reassigned_added_and_removed() {
    let (mut s, item) = session();
    // "world." was the guest: a new name adds the speaker, and the paragraphs follow
    s.execute("transcript.setSpeaker", json!({"from": 2, "speaker": "Guest"})).unwrap();
    let v = inspect(&mut s);
    assert_eq!(
        paragraphs(&v),
        [("Speaker 1".into(), "Hello um".into()), ("Guest".into(), "world.".into()), ("Speaker 2".into(), "Second speaker here.".into())]
    );
    assert_eq!(v["speakers"], json!(["Speaker 1", "Guest", "Speaker 2"]));

    // an existing name is reused, not added again
    s.execute("transcript.setSpeaker", json!({"from": 3, "to": 5, "speaker": "Guest"})).unwrap();
    assert_eq!(s.project.transcripts[&item].speakers.len(), 3);
    assert_eq!(paragraphs(&inspect(&mut s)), [("Speaker 1".into(), "Hello um".into()), ("Guest".into(), "world. Second speaker here.".into())]);

    // remove a speaker nobody speaks as; then one with words, handing them on
    s.execute("transcript.removeSpeaker", json!({"speaker": "Speaker 2"})).unwrap();
    assert_eq!(s.project.transcripts[&item].speakers.iter().map(|k| k.name.as_str()).collect::<Vec<_>>(), ["Speaker 1", "Guest"]);
    assert_eq!(inspect(&mut s)["words"][5]["speaker"], "Guest", "later speakers moved down with their words");
    let r = s.execute("transcript.removeSpeaker", json!({"speaker": "Speaker 1", "replaceWith": "Host"})).unwrap();
    assert_eq!(r["words"], 2);
    assert_eq!(inspect(&mut s)["words"][0]["speaker"], "Host");
    assert!(s.execute("transcript.removeSpeaker", json!({"speaker": "Nobody"})).is_err());
    assert!(s.execute("transcript.removeSpeaker", json!({"speaker": "Host", "replaceWith": "Host"})).is_err());

    s.execute("transcript.addSpeaker", json!({"name": "Producer"})).unwrap();
    assert!(s.execute("transcript.addSpeaker", json!({"name": "Producer"})).is_err(), "already there");
    assert_eq!(s.project.transcripts[&item].speakers.len(), 3);
    // no speaker at all
    s.execute("transcript.setSpeaker", json!({"from": 0, "speaker": null})).unwrap();
    assert_eq!(inspect(&mut s)["words"][0]["speaker"], Value::Null);
    s.project.transcripts[&item].check().unwrap();
}

#[test]
fn paragraphs_split_and_join() {
    let (mut s, item) = session();
    assert_eq!(paragraphs(&inspect(&mut s)).len(), 2);
    s.execute("transcript.splitParagraph", json!({"at": 4})).unwrap();
    assert_eq!(
        paragraphs(&inspect(&mut s)),
        [("Speaker 1".into(), "Hello um world.".into()), ("Speaker 2".into(), "Second".into()), ("Speaker 2".into(), "speaker here.".into())]
    );
    assert!(s.execute("transcript.splitParagraph", json!({"at": 4})).is_err(), "already a paragraph start");
    assert!(s.execute("transcript.splitParagraph", json!({"at": 0})).is_err());

    // join the first two: across the speaker change and the pause, said by the first speaker
    let r = s.execute("transcript.mergeParagraphs", json!({"from": 1, "to": 3})).unwrap();
    assert_eq!(r["paragraphs"], 2);
    assert_eq!(paragraphs(&inspect(&mut s)), [("Speaker 1".into(), "Hello um world. Second".into()), ("Speaker 2".into(), "speaker here.".into())]);
    assert!(s.execute("transcript.mergeParagraphs", json!({"from": 0, "to": 2})).is_err(), "one paragraph");

    // giving part of a joined paragraph to someone else splits it again there
    s.execute("transcript.setSpeaker", json!({"from": 3, "speaker": "Speaker 2"})).unwrap();
    assert_eq!(paragraphs(&inspect(&mut s))[0].1, "Hello um world.");
    s.project.transcripts[&item].check().unwrap();
    // the breaks are stored with the project
    let saved = serde_json::to_value(&*s.project.transcripts[&item]).unwrap();
    assert_eq!(saved["words"][4]["para"], true);
    assert!(saved["words"][0].get("para").is_none(), "nothing is written for a word without one");
}

#[test]
fn pauses_and_fillers_are_listed_and_removed_one_at_a_time() {
    let (mut s, _) = session();
    let r = s.execute("transcript.findPauses", json!({"minSeconds": 1.0})).unwrap();
    assert_eq!(r["pauses"].as_array().unwrap().len(), 1, "{r}");
    assert_eq!(r["pauses"][0]["after"], 2);
    assert!((r["pauses"][0]["seconds"].as_f64().unwrap() - 1.2).abs() < 0.01);
    assert_eq!(s.execute("transcript.findPauses", json!({"minSeconds": 0.05})).unwrap()["pauses"].as_array().unwrap().len(), 3);
    let r = s.execute("transcript.findFillers", json!({})).unwrap();
    assert_eq!(r["fillers"], json!([{"from": 1, "to": 1, "text": "um", "start": r["fillers"][0]["start"], "end": r["fillers"][0]["end"]}]));
    let r = s.execute("transcript.findFillers", json!({"fillers": ["second speaker", "hello"]})).unwrap();
    assert_eq!(r["fillers"].as_array().unwrap().len(), 2);

    let before = s.active_sequence().unwrap().duration();
    // lift: the time stays, the sound of the pause goes
    let r = s.execute("transcript.removePauses", json!({"minSeconds": 0.05, "keepSeconds": 0.0, "mode": "lift", "after": [2]})).unwrap();
    assert_eq!(r["removed"], 1, "only the pause after word 2: {r}");
    assert_eq!(s.active_sequence().unwrap().duration(), before);
    s.execute("edit.undo", json!({})).unwrap();
    // extract one filler by the word it starts at; a word that is no filler removes nothing
    assert_eq!(s.execute("transcript.removeFillers", json!({"at": [0]})).unwrap()["removed"], 0);
    assert_eq!(s.execute("transcript.removeFillers", json!({"at": [1]})).unwrap()["removed"], 1);
    assert!(s.active_sequence().unwrap().duration() < before);
    assert!(s.execute("transcript.removePauses", json!({"mode": "delete"})).is_err());
    s.active_sequence().unwrap().check().unwrap();
}

#[test]
fn a_transcript_goes_out_and_comes_back_in() {
    let (mut s, item) = session();
    s.execute("transcript.setSpeaker", json!({"from": 0, "to": 2, "speaker": "Host"})).unwrap();
    s.execute("transcript.splitParagraph", json!({"at": 4})).unwrap();
    let original = (*s.project.transcripts[&item]).clone();

    // the panel's JSON layout: segments are the paragraphs, times in seconds
    let path = temp("clip.json");
    let r = s.execute("transcript.exportFile", json!({"path": path, "item": item.0})).unwrap();
    assert_eq!((r["words"].as_u64(), r["paragraphs"].as_u64()), (Some(6), Some(3)));
    let v: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(v["segments"].as_array().unwrap().len(), 3);
    assert_eq!(v["speakers"].as_array().unwrap().len(), 3, "a speaker without words is kept: {}", v["speakers"]);
    assert_eq!(v["segments"][0]["speaker"], v["speakers"][2]["id"]);
    assert_eq!(v["segments"][0]["words"][2]["eos"], true);
    assert_eq!(v["segments"][0]["words"][0]["type"], "word");
    s.execute("transcript.delete", json!({"items": [item.0]})).unwrap();
    let r = s.execute("transcript.import", json!({"item": item.0, "path": path})).unwrap();
    assert_eq!((r["words"].as_u64(), r["speakers"].as_u64()), (Some(6), Some(3)));
    let back = &s.project.transcripts[&item];
    assert_eq!(back.words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>(), original.words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>());
    assert_eq!(back.speakers, original.speakers);
    for (a, b) in back.words.iter().zip(&original.words) {
        assert!((a.start.0 - b.start.0).abs() < Tick::from_seconds_f64(0.001).0, "within a millisecond");
        assert_eq!(a.speaker, b.speaker);
    }
    assert_eq!(paragraphs(&inspect(&mut s)).len(), 3, "the paragraphs came back");

    // the project's own layout is exact
    let path = temp("clip.native.json");
    s.execute("transcript.set", json!({"item": item.0, "transcript": serde_json::to_value(&original).unwrap()})).unwrap();
    s.execute("transcript.exportFile", json!({"path": path, "item": item.0, "format": "native"})).unwrap();
    s.execute("transcript.delete", json!({"items": [item.0]})).unwrap();
    s.execute("transcript.import", json!({"item": item.0, "path": path})).unwrap();
    assert_eq!(s.project.transcripts[&item].words, original.words);

    // text and CSV: one paragraph a block or a row, sequence timecodes
    let (txt, csv) = (temp("seq.txt"), temp("seq.csv"));
    s.execute("transcript.exportFile", json!({"path": txt})).unwrap();
    s.execute("transcript.exportFile", json!({"path": csv})).unwrap();
    let text = std::fs::read_to_string(&txt).unwrap();
    let blocks: Vec<&str> = text.trim_end().split("\n\n").collect();
    assert_eq!(blocks.len(), 3, "{text}");
    let lines: Vec<&str> = blocks[0].lines().collect();
    assert!(lines[0].contains(" - ") && lines[0].starts_with("00:00:"), "{}", lines[0]);
    assert_eq!(&lines[1..], ["Host", "Hello um world."]);
    let rows = std::fs::read_to_string(&csv).unwrap();
    assert_eq!(rows.lines().next(), Some("Speaker Name,Start Time,End Time,Text"));
    assert_eq!(rows.lines().count(), 4);
    assert!(rows.lines().nth(1).unwrap().starts_with("\"Host\",\"00:00:"));
    assert!(s.execute("transcript.exportFile", json!({"path": temp("seq.docx")})).is_err());
    assert!(s.execute("transcript.import", json!({"item": item.0, "path": txt})).is_err(), "a text file is merged, not imported");
}

#[test]
fn a_corrected_text_file_is_merged_into_the_timings() {
    let (mut s, item) = session();
    let original = (*s.project.transcripts[&item]).clone();
    let path = temp("clip.txt");
    s.execute("transcript.exportFile", json!({"path": path, "item": item.0})).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    // fix a word, drop the filler, rename the second speaker, add a word
    let corrected = text.replace("Hello um world.", "Hello, World.").replace("Speaker 2", "Dana").replace("speaker here.", "speaker is here.");
    assert_ne!(corrected, text);
    std::fs::write(&path, corrected).unwrap();
    let r = s.execute("transcript.mergeText", json!({"item": item.0, "path": path})).unwrap();
    assert_eq!(r["words"], 6);
    let t = &s.project.transcripts[&item];
    assert_eq!(t.words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>(), ["Hello,", "World.", "Second", "speaker", "is", "here."]);
    assert_eq!((t.words[0].start, t.words[0].end), (original.words[0].start, original.words[0].end), "a kept word keeps its time");
    assert_eq!((t.words[1].start, t.words[1].end), (original.words[2].start, original.words[2].end));
    assert_eq!(t.words[3].start, original.words[4].start);
    assert_eq!(t.words[5].end, original.words[5].end);
    assert_eq!(t.speaker_name(&t.words[2]).as_deref(), Some("Dana"));
    assert_eq!(t.speaker_name(&t.words[0]).as_deref(), Some("Speaker 1"));
    t.check().unwrap();

    // plain text without the layout works too; another clip's text is refused
    s.execute("transcript.mergeText", json!({"item": item.0, "text": "Hello, World. Second speaker was here."})).unwrap();
    assert_eq!(s.project.transcripts[&item].words[4].text, "was");
    assert!(s.execute("transcript.mergeText", json!({"item": item.0, "text": "   "})).is_err());
    assert!(s.execute("transcript.mergeText", json!({"item": item.0})).is_err());
}

#[test]
fn source_text_marks_the_source_monitor() {
    let (mut s, item) = session();
    let r = s.execute("transcript.inspect", json!({"item": item.0})).unwrap();
    assert_eq!(texts(&r).len(), 6);
    let t = (*s.project.transcripts[&item]).clone();
    assert_eq!(r["words"][3]["start"].as_i64(), Some(t.words[3].start.0), "media time");
    let r = s.execute("transcript.selectSource", json!({"item": item.0, "from": 3, "to": 5})).unwrap();
    assert_eq!(s.state.source_item, Some(item));
    let view = crate::clip_ops::source_view(&s, item).unwrap();
    let (a, b) = (Tick(r["start"].as_i64().unwrap()), Tick(r["end"].as_i64().unwrap()));
    assert_eq!(view.mark_in, Some(a));
    assert_eq!(view.mark_out, Some(b - view.rate.frame_duration()), "Out is the last frame inside");
    assert!(a <= t.words[3].start && b >= t.words[5].end, "the words are inside the marks");
    assert!(t.words[3].start - a < view.rate.frame_duration() && b - t.words[5].end <= view.rate.frame_duration());
    assert_eq!(s.state.source_playhead, a);
    assert_eq!(view.selected_range().duration, b - a);
    assert!(s.execute("transcript.selectSource", json!({"item": item.0, "from": 99})).is_err());
}

/// A transcript file from another editor marks a filler it heard as a word with no text, tagged
/// as a disfluency. It comes in as a filler mark: listed and cut like a filler word, left out of
/// what is read (text files, captions), kept by a merge of corrected text, and written back the
/// way it came.
#[test]
fn filler_marks_come_in_from_a_transcript_file_and_go_back_out() {
    let (mut s, item) = session();
    // media time of the part of the clip the sequence uses
    let base = s.active_sequence().unwrap().audio_tracks[0].items[0].source_in.0 as f64 / filmcraft_time::TICKS_PER_SECOND as f64;
    let word = |text: &str, start: f64, tags: Value| json!({"text": text, "start": base + start, "duration": 0.3, "confidence": 1.0, "eos": false, "tags": tags, "type": "word"});
    let file = json!({
        "language": "en-us",
        "speakers": [{"id": "a", "name": "Host"}],
        "segments": [{"start": base + 0.2, "duration": 1.6, "speaker": "a", "language": "en-us",
            "words": [word("Hello", 0.2, json!([])), word("", 0.6, json!(["disfluency"])), word("", 0.95, json!([])), word("world.", 1.0, json!([]))]}],
    });
    let path = temp("fillers.json");
    std::fs::write(&path, file.to_string()).unwrap();
    s.execute("transcript.import", json!({"item": item.0, "path": path})).unwrap();
    let source = s.execute("transcript.inspect", json!({"item": item.0})).unwrap();
    assert_eq!(texts(&source), ["Hello", "[filler]", "world."], "the untagged empty word is dropped");

    // listed as a filler, with no filler word list at all
    let found = s.execute("transcript.findFillers", json!({"item": item.0, "fillers": []})).unwrap();
    assert_eq!(found["fillers"].as_array().unwrap().len(), 1);
    assert_eq!(found["fillers"][0]["from"], 1);

    // out again as it came in; text for reading leaves the mark out
    let out = temp("fillers-out.json");
    s.execute("transcript.exportFile", json!({"item": item.0, "path": out})).unwrap();
    let back: Value = serde_json::from_str(&std::fs::read_to_string(&out).unwrap()).unwrap();
    let words = back["segments"][0]["words"].as_array().unwrap();
    assert_eq!((words[1]["text"].as_str(), &words[1]["tags"]), (Some(""), &json!(["disfluency"])));
    assert_eq!(words[0]["tags"], json!([]));
    let txt = temp("fillers.txt");
    s.execute("transcript.exportFile", json!({"item": item.0, "path": txt})).unwrap();
    assert!(std::fs::read_to_string(&txt).unwrap().contains("Hello world."));

    // a corrected text file has no marks in it: the mark stays where it was
    let merged = s.execute("transcript.mergeText", json!({"item": item.0, "text": "Hello World!"})).unwrap();
    assert_eq!(merged["changed"], 1);
    let after = s.execute("transcript.inspect", json!({"item": item.0})).unwrap();
    assert_eq!(texts(&after), ["Hello", "[filler]", "World!"]);
    assert_eq!(after["words"][1]["start"], source["words"][1]["start"]);

    // nobody reads a filler mark in a caption
    assert_eq!(texts(&inspect(&mut s)), ["Hello", "[filler]", "World!"], "the sequence hears the mark too");
    s.execute("transcript.createCaptions", json!({})).unwrap();
    let track = s.active_sequence().unwrap().caption_tracks.last().unwrap().clone();
    let read: Vec<&str> = track.captions.iter().map(|c| c.text.as_str()).collect();
    assert_eq!(read.join(" "), "Hello World!");
    // and one cut removes it from the sequence
    let before = s.active_sequence().unwrap().duration();
    s.execute("transcript.removeFillers", json!({"fillers": []})).unwrap();
    assert!(s.active_sequence().unwrap().duration() < before);
}

/// Junk parameters to the commands that change a transcript, the clipboard or a file: each is
/// refused without a panic, with nothing changed and no undo step.
#[test]
fn hostile_parameters_are_refused_without_changes() {
    let (mut s, item) = session();
    let snap = (*s.project).clone();
    let undo0 = s.history.undo.len();
    let huge = "word ".repeat(300_000);
    let missing = temp("no-such-folder/none.json");
    let out = temp("hostile.docx");
    let nowhere = 999_999_999u64;
    let cases: Vec<(&str, Value)> = vec![
        ("transcript.editText", json!({})),
        ("transcript.editText", json!({"from": 0})),
        ("transcript.editText", json!({"from": 0, "text": 7})),
        ("transcript.editText", json!({"from": -1, "text": "x"})),
        ("transcript.editText", json!({"from": 1.5, "text": "x"})),
        ("transcript.editText", json!({"from": "0", "text": "x"})),
        ("transcript.editText", json!({"from": 6, "text": "x"})),
        ("transcript.editText", json!({"from": 0, "to": 99, "text": "x"})),
        ("transcript.editText", json!({"from": 0, "to": -2, "text": "x"})),
        ("transcript.editText", json!({"from": 0, "to": "1", "text": "x"})),
        ("transcript.editText", json!({"from": u64::MAX, "text": "x"})),
        ("transcript.editText", json!({"from": 1e308, "text": "x"})),
        ("transcript.editText", json!({"from": 0, "text": "x", "item": nowhere})),
        ("transcript.replace", json!({})),
        ("transcript.replace", json!({"query": "   ", "with": "x"})),
        ("transcript.replace", json!({"query": 5, "with": "x"})),
        ("transcript.replace", json!({"query": "hello", "with": "x", "index": 99})),
        ("transcript.replace", json!({"query": "hello", "with": "x", "index": -1})),
        ("transcript.replace", json!({"query": "hello", "with": "x", "index": "0"})),
        ("transcript.replace", json!({"query": "hello", "with": "x", "item": nowhere})),
        ("transcript.setSpeaker", json!({})),
        ("transcript.setSpeaker", json!({"from": 0})),
        ("transcript.setSpeaker", json!({"from": 0, "speaker": 7})),
        ("transcript.setSpeaker", json!({"from": 0, "speaker": "  "})),
        ("transcript.setSpeaker", json!({"from": 99, "speaker": "A"})),
        ("transcript.setSpeaker", json!({"from": -1, "speaker": "A"})),
        ("transcript.setSpeaker", json!({"from": 0, "to": 2.5, "speaker": "A"})),
        ("transcript.addSpeaker", json!({})),
        ("transcript.addSpeaker", json!({"name": ""})),
        ("transcript.addSpeaker", json!({"name": 3})),
        ("transcript.addSpeaker", json!({"name": "A", "item": nowhere})),
        ("transcript.removeSpeaker", json!({})),
        ("transcript.removeSpeaker", json!({"speaker": "Nobody"})),
        ("transcript.removeSpeaker", json!({"speaker": "Speaker 1", "replaceWith": "Speaker 1"})),
        ("transcript.splitParagraph", json!({})),
        ("transcript.splitParagraph", json!({"at": 99})),
        ("transcript.splitParagraph", json!({"at": -1})),
        ("transcript.splitParagraph", json!({"at": "1"})),
        ("transcript.splitParagraph", json!({"at": 0})),
        ("transcript.mergeParagraphs", json!({})),
        ("transcript.mergeParagraphs", json!({"from": 0, "to": 99})),
        ("transcript.mergeParagraphs", json!({"from": 0, "to": 1})),
        ("transcript.mergeText", json!({})),
        ("transcript.mergeText", json!({"item": item.0})),
        ("transcript.mergeText", json!({"item": item.0, "text": "   "})),
        ("transcript.mergeText", json!({"item": nowhere, "text": "x"})),
        ("transcript.mergeText", json!({"item": item.0, "text": huge})),
        ("transcript.mergeText", json!({"item": item.0, "path": missing})),
        ("transcript.import", json!({})),
        ("transcript.import", json!({"item": item.0})),
        ("transcript.import", json!({"item": item.0, "path": missing})),
        ("transcript.import", json!({"item": nowhere, "path": missing})),
        ("transcript.exportFile", json!({})),
        ("transcript.exportFile", json!({"path": out})),
        ("transcript.exportFile", json!({"path": out, "format": 3})),
        ("transcript.exportFile", json!({"path": missing})),
        ("transcript.exportFile", json!({"path": out, "format": "json", "item": nowhere})),
        ("transcript.selectSource", json!({})),
        ("transcript.selectSource", json!({"item": item.0})),
        ("transcript.selectSource", json!({"item": item.0, "from": 99})),
        ("transcript.selectSource", json!({"item": item.0, "from": -1})),
        ("transcript.selectSource", json!({"item": item.0, "from": 0, "to": "2"})),
        ("transcript.selectSource", json!({"item": nowhere, "from": 0})),
        ("transcript.copy", json!({})),
        ("transcript.copy", json!({"from": 99})),
        ("transcript.paste", json!({})),
        ("transcript.paste", json!({"at": 0})),
        ("transcript.removeMatches", json!({})),
        ("transcript.removeMatches", json!({"query": "hello", "mode": "sideways"})),
        ("transcript.removeMatches", json!({"query": "hello", "mode": 3})),
        ("transcript.removeFillers", json!({"mode": 3})),
        ("transcript.removePauses", json!({"mode": ["lift"]})),
        ("transcript.markSection", json!({})),
        ("transcript.markSection", json!({"from": 99})),
        ("transcript.markSection", json!({"from": 0, "to": 99})),
        ("transcript.markSection", json!({"from": -1})),
        ("transcript.markSection", json!({"from": "0"})),
        ("transcript.markSection", json!({"from": 0, "to": 1.5})),
        ("transcript.markSection", json!({"from": 0, "name": 7})),
        ("transcript.markSection", json!({"from": 0, "color": "plaid"})),
        ("transcript.markSection", json!({"from": 0, "item": nowhere})),
        ("transcript.markSection", json!({"from": 99, "item": item.0})),
        ("transcript.selectSection", json!({})),
        ("transcript.selectSection", json!({"marker": "1"})),
        ("transcript.selectSection", json!({"marker": nowhere})),
        ("transcript.selectSection", json!({"marker": -1})),
        ("transcript.move", json!({})),
        ("transcript.move", json!({"from": 0})),
        ("transcript.move", json!({"from": 0, "to": 1, "at": 1})),
        ("transcript.move", json!({"from": 0, "to": 1, "at": 2})),
        ("transcript.move", json!({"from": 2, "at": 2})),
        ("transcript.move", json!({"from": 0, "at": 99})),
        ("transcript.move", json!({"from": 99, "at": 0})),
        ("transcript.move", json!({"from": 1, "at": -1})),
        ("transcript.move", json!({"from": 1, "at": "0"})),
        ("transcript.goToSection", json!({"direction": "sideways"})),
        ("transcript.goToSection", json!({"direction": 1})),
        ("transcript.goToSection", json!({"item": nowhere})),
        ("transcript.sections", json!({"item": nowhere})),
    ];
    for (id, p) in &cases {
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| s.execute(id, p.clone())));
        let shown = if p.to_string().len() > 200 { "(long text)".to_string() } else { p.to_string() };
        assert!(r.is_ok(), "{id} panicked on {shown}");
        // `execute` turns a handler's panic into an error of its own: that is a panic too
        match r.unwrap() {
            Ok(_) => panic!("{id} accepted {shown}"),
            Err(e) => assert!(!e.to_string().contains("internal error in"), "{id} panicked on {shown}: {e}"),
        }
        assert_eq!(*s.project, snap, "{id} changed the project on {shown}");
        assert_eq!(s.history.undo.len(), undo0, "{id} left an undo step on {shown}");
        assert!(s.state.clipboard.is_empty(), "{id} filled the clipboard on {shown}");
    }
    assert!(!std::path::Path::new(&out).exists(), "a refused export writes no file");

    // with text on the clipboard, a paste still needs a word it can find
    s.execute("transcript.copy", json!({"from": 0})).unwrap();
    for p in [json!({"at": 99}), json!({"at": -1}), json!({"at": 1.5}), json!({"at": "0"}), json!({"mode": "sideways"}), json!({"at": 0, "mode": 3})] {
        assert!(s.execute("transcript.paste", p.clone()).is_err(), "{p}");
        assert_eq!(*s.project, snap, "{p}");
        assert_eq!(s.history.undo.len(), undo0, "{p}");
    }
}

/// A transcript that is out of order (an old or hand-made project can hold one) does not stop a
/// correction to another clip; a change to that transcript itself is still refused.
#[test]
fn an_out_of_order_transcript_elsewhere_does_not_stop_an_edit() {
    let (mut s, item) = session();
    let other = s.project.items.keys().copied().find(|i| s.project.resolve_media(*i).is_some_and(|(root, _, _)| root == *i && root != item)).unwrap();
    let broken = Transcript { words: vec![Word::new("late", Tick(500), Tick(900)), Word::new("early", Tick(0), Tick(700))], ..Default::default() };
    assert!(broken.check().is_err());
    Arc::make_mut(&mut s.project).transcripts.insert(other, Arc::new(broken.clone()));

    let at = texts(&inspect(&mut s)).iter().position(|t| t == "world.").unwrap();
    s.execute("transcript.editText", json!({"from": at, "text": "World!"})).unwrap();
    assert_eq!(texts(&inspect(&mut s))[at], "World!");
    assert_eq!(*s.project.transcripts[&other], broken, "the other clip's transcript is as it was");

    let undo = s.history.undo.len();
    assert!(s.execute("transcript.setSpeaker", json!({"item": other.0, "from": 0, "speaker": "A"})).is_err());
    assert_eq!(*s.project.transcripts[&other], broken);
    assert_eq!(s.history.undo.len(), undo);
}

/// Copying text is journaled like any other copy: a recovery that replays the paste after it
/// needs the clipboard the copy filled.
#[test]
fn copying_text_is_journaled_before_the_paste_that_needs_it() {
    let (mut s, _) = session();
    let from = s.journal.len();
    s.execute("transcript.copy", json!({"from": 0})).unwrap();
    s.execute("transcript.paste", json!({"at": 0})).unwrap();
    let ids: Vec<&str> = s.journal[from..].iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(ids, ["transcript.copy", "transcript.paste"]);
}

/// Pasting after the last word starts on the first frame at or after that word's end: no frame
/// of the last clip is pushed out of place and none is left empty before the pasted text.
#[test]
fn pasting_after_the_last_word_starts_where_that_word_ends() {
    let (mut s, _) = session();
    let rate = s.sequence_rate();
    let v = inspect(&mut s);
    let n = v["words"].as_array().unwrap().len();
    let end = Tick(v["words"][n - 1]["end"].as_i64().unwrap());
    s.execute("transcript.copy", json!({"from": 0})).unwrap();
    let r = s.execute("transcript.paste", json!({"at": n})).unwrap();
    let at = Tick(r["start"].as_i64().unwrap());
    assert_eq!(rate.snap(at), at, "on a frame");
    assert!(at >= end, "not inside the last word");
    assert!(at - end < rate.frame_duration(), "and less than a frame after it: {at:?} for a word ending at {end:?}");
}

/// Clicking from word to word marks In and Out each time; a run of such selections is one undo
/// step, so Undo goes back past them to the last edit, with the marks as they were before it.
#[test]
fn selecting_words_one_after_another_is_one_undo_step() {
    let (mut s, _) = session();
    let marks = |s: &Session| {
        let q = s.active_sequence().unwrap();
        (q.mark_in, q.mark_out)
    };
    s.execute("transcript.extract", json!({"from": 1})).unwrap();
    let (steps, before) = (s.history.undo.len(), marks(&s));
    for (a, b) in [(0, 0), (2, 3), (3, 4), (0, 4)] {
        s.execute("transcript.select", json!({"from": a, "to": b})).unwrap();
    }
    assert_eq!(s.history.undo.len(), steps + 1, "{:?}", s.history.undo.iter().map(|u| &u.0).collect::<Vec<_>>());
    assert_ne!(marks(&s), before);
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(marks(&s), before, "one undo restores the marks from before the clicks");
    assert_eq!(texts(&inspect(&mut s)).len(), 5, "and leaves the extract in place");
    // a selection after another edit is a step of its own again
    s.execute("transcript.select", json!({"from": 1})).unwrap();
    s.execute("transcript.editText", json!({"from": 0, "text": "Hi"})).unwrap();
    s.execute("transcript.select", json!({"from": 2})).unwrap();
    assert_eq!(s.history.undo.len(), steps + 3);
}

/// Sections: markers with a duration over words. One is made from words (named from them, or as
/// given), listed with its words, selected as In and Out, and stepped to from the playhead; an
/// instant marker is not a section. In the source view they are the clip's own markers.
#[test]
fn sections_are_marked_listed_selected_and_stepped_through() {
    let (mut s, item) = session();
    let rate = s.sequence_rate();
    let words = super::sequence_words(&s);
    let undo = s.history.undo.len();
    let a = s.execute("transcript.markSection", json!({"from": 0, "to": 2})).unwrap();
    assert_eq!(a["name"], "Hello um world", "named from its words, without the closing stop");
    assert_eq!(s.history.undo.len(), undo + 1, "one undo step");
    let b = s.execute("transcript.markSection", json!({"from": 3, "to": 5, "name": "Answer", "color": "rose"})).unwrap();
    s.execute("markers.add", json!({"time": words[1].start.0, "name": "Beat"})).unwrap();
    let q = s.active_sequence().unwrap();
    let m = q.markers.iter().find(|m| m.id.0 == b["marker"].as_u64().unwrap()).unwrap();
    assert_eq!(m.name, "Answer");
    assert_eq!(m.start, rate.snap(words[3].start), "it starts on the frame of its first word");
    assert!(m.start + m.duration >= words[5].end && m.start + m.duration - rate.frame_duration() < words[5].end, "and ends on the frame after its last");

    let listed = s.execute("transcript.sections", json!({})).unwrap();
    let got: Vec<(String, u64, u64, String)> = listed["sections"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| (x["name"].as_str().unwrap().into(), x["from"].as_u64().unwrap(), x["to"].as_u64().unwrap(), x["text"].as_str().unwrap().into()))
        .filter(|x| x.0 != "Beat")
        .collect();
    assert!(got.contains(&("Hello um world".into(), 0, 2, "Hello um world.".into())), "{got:?}");
    assert!(got.contains(&("Answer".into(), 3, 5, "Second speaker here.".into())), "{got:?}");
    assert!(!listed.to_string().contains("\"name\":\"Beat\""), "an instant marker is not a section");

    // select a section: its words are marked In and Out
    s.execute("transcript.selectSection", json!({"marker": b["marker"]})).unwrap();
    let q = s.active_sequence().unwrap();
    let span = tx_range(&words, 3, 5, rate);
    assert_eq!((q.mark_in, q.mark_out), (Some(span.0), Some(span.1 - rate.frame_duration())));

    // step through them from the start
    s.execute("playhead.set", json!({"time": 0})).unwrap();
    let ours = |v: &Value| v["section"]["marker"].as_u64();
    let mut seen = Vec::new();
    loop {
        let r = s.execute("transcript.goToSection", json!({})).unwrap();
        let Some(id) = ours(&r) else { break };
        assert!(seen.len() < 20, "stepping ends");
        assert_eq!(s.playhead(), rate.snap(words[r["section"]["from"].as_u64().unwrap() as usize].start));
        seen.push(id);
    }
    let (ia, ib) = (a["marker"].as_u64().unwrap(), b["marker"].as_u64().unwrap());
    let (pa, pb) = (seen.iter().position(|x| *x == ia).unwrap(), seen.iter().position(|x| *x == ib).unwrap());
    assert!(pa < pb, "in the order they are spoken: {seen:?}");
    // past the last one, Previous goes back to the one before it
    let back = s.execute("transcript.goToSection", json!({"direction": "previous"})).unwrap();
    assert_eq!(ours(&back), Some(seen[seen.len() - 2]));

    // the source view: the clip's own markers, with the clip open in the Source monitor
    let before = s.active_sequence().unwrap().markers.clone();
    let c = s.execute("transcript.markSection", json!({"item": item.0, "from": 4, "to": 5, "name": ""})).unwrap();
    assert_eq!(s.active_sequence().unwrap().markers, before, "the sequence's markers are left alone");
    assert_eq!(s.state.source_item, Some(item));
    let own = s.execute("transcript.sections", json!({"item": item.0})).unwrap();
    let own = own["sections"].as_array().unwrap();
    assert_eq!(own.len(), 1);
    assert_eq!((own[0]["marker"].clone(), own[0]["name"].clone(), own[0]["text"].clone()), (c["marker"].clone(), json!(""), json!("speaker here.")));
    s.execute("transcript.selectSection", json!({"item": item.0, "marker": c["marker"]})).unwrap();
    let view = crate::clip_ops::source_view(&s, item).unwrap();
    assert!(view.mark_in.is_some() && view.mark_out.is_some());
}

/// A word range's frames: start, and the frame after the end.
fn tx_range(words: &[filmcraft_edit::transcript::SeqWord], a: usize, b: usize, rate: filmcraft_time::FrameRate) -> (Tick, Tick) {
    let r = filmcraft_edit::transcript::word_range(words, a, b, rate).unwrap();
    (r.start, r.end())
}

#[test]
fn a_section_is_named_from_its_first_words() {
    use super::sections::name_from;
    let w = |t: &str| filmcraft_edit::transcript::SeqWord {
        text: t.into(),
        start: Tick::ZERO,
        end: Tick::ZERO,
        clip: filmcraft_project::ClipId(0),
        item: ItemId(0),
        index: 0,
        track: 0,
        speaker: None,
        confidence: 1.0,
        para: None,
    };
    assert_eq!(name_from(&[w("Well,"), w("[filler]"), w("it"), w("started.")]), "Well, it started");
    let long: Vec<_> = "one two three four five six seven eight".split(' ').map(w).collect();
    assert_eq!(name_from(&long), "one two three four five six…");
    assert_eq!(name_from(&[w("Supercalifragilisticexpialidocious-and-then-some-more-words")]), "Supercalifragilisticexpialidocious-and-then-som…");
    assert_eq!(name_from(&[]), "");
}

/// Moving words: they and their footage go before another word (or after the last), where they
/// were closes up, nothing is lost, and the moved words are selected where they landed. One undo
/// step, and the clipboard keeps what was copied before.
#[test]
fn words_are_moved_before_another_word_in_one_undo_step() {
    let (mut s, _) = session();
    let length = |s: &Session| s.active_sequence().unwrap().duration();
    let full = length(&s);
    s.execute("transcript.copy", json!({"from": 1})).unwrap();
    let copied = s.state.clipboard.clone();
    let steps = s.history.undo.len();

    // the second speaker first
    let r = s.execute("transcript.move", json!({"from": 3, "to": 5, "at": 0})).unwrap();
    assert_eq!(texts(&inspect(&mut s)), ["Second", "speaker", "here.", "Hello", "um", "world."]);
    assert_eq!((r["from"].as_u64(), r["to"].as_u64()), (Some(0), Some(2)), "{r}");
    assert_eq!(length(&s), full, "nothing lost, no gap left");
    assert_eq!(s.history.undo.len(), steps + 1, "{:?}", s.history.undo.iter().map(|u| &u.0).collect::<Vec<_>>());
    assert_eq!(s.history.undo.last().unwrap().0, "Move Text");
    assert_eq!(s.state.clipboard, copied, "the clipboard is as it was");
    let words = super::sequence_words(&s);
    let q = s.active_sequence().unwrap();
    assert_eq!(q.mark_in, Some(filmcraft_edit::transcript::word_range(&words, 0, 2, s.sequence_rate()).unwrap().start), "the moved words are selected");

    // a word to the end: after the last word
    s.execute("transcript.move", json!({"from": 3, "at": 6})).unwrap();
    assert_eq!(texts(&inspect(&mut s)), ["Second", "speaker", "here.", "um", "world.", "Hello"]);
    // later in the text: before a word after them
    s.execute("transcript.move", json!({"from": 3, "at": 5})).unwrap();
    assert_eq!(texts(&inspect(&mut s)), ["Second", "speaker", "here.", "world.", "um", "Hello"]);
    assert_eq!(length(&s), full);

    // each move is undone in one step
    for _ in 0..3 {
        s.execute("edit.undo", json!({})).unwrap();
    }
    assert_eq!(texts(&inspect(&mut s)), ["Hello", "um", "world.", "Second", "speaker", "here."]);
}

/// `item` that is not an item id (text, a fraction) is refused, not read as "no item": the command
/// would then work on the whole sequence transcript instead of one clip's, or on another clip.
#[test]
fn an_item_that_is_not_an_id_is_refused_not_read_as_the_sequence() {
    let (mut s, item) = session();
    let snap = (*s.project).clone();
    let out = temp("not-an-item.json");
    let _ = std::fs::remove_file(&out);
    for bad_item in [json!(item.0.to_string()), json!(item.0 as f64 + 0.5), json!([item.0])] {
        for (id, args) in [
            ("transcript.editText", json!({"from": 0, "text": "Hi"})),
            ("transcript.setSpeaker", json!({"from": 0, "speaker": "Ann"})),
            ("transcript.addSpeaker", json!({"name": "Ann"})),
            ("transcript.markSection", json!({"from": 0, "to": 1})),
            ("transcript.exportFile", json!({"path": out})),
            ("transcript.findPauses", json!({})),
            ("transcript.sections", json!({})),
            ("transcript.goToSection", json!({})),
        ] {
            let mut args = args;
            args["item"] = bad_item.clone();
            assert!(s.execute(id, args.clone()).is_err(), "{id} accepted {args}");
            assert_eq!(*s.project, snap, "{id} changed the project on {args}");
        }
    }
    assert!(!std::path::Path::new(&out).exists(), "nothing was exported");
    // null is no item: the sequence transcript
    assert!(s.execute("transcript.findPauses", json!({"item": null})).is_ok());
}

/// A filter of results that is not a list of word indices is refused: read as absent, it would
/// remove every result instead of the one named. An empty list removes none.
#[test]
fn a_malformed_filter_removes_nothing() {
    let (mut s, _) = session();
    let snap = (*s.project).clone();
    for (id, args) in [
        ("transcript.removeMatches", json!({"query": "e", "at": 0})),
        ("transcript.removeMatches", json!({"query": "e", "at": [0.5]})),
        ("transcript.removeMatches", json!({"query": "e", "at": ["0"]})),
        ("transcript.removeFillers", json!({"at": 1})),
        ("transcript.removePauses", json!({"minSeconds": 0.5, "after": 2})),
    ] {
        assert!(s.execute(id, args.clone()).is_err(), "{id} accepted {args}");
        assert_eq!(*s.project, snap, "{id} changed the project on {args}");
    }
    let r = s.execute("transcript.removeFillers", json!({"at": []})).unwrap();
    assert_eq!(r["removed"], 0);
    assert_eq!(*s.project, snap);
}

/// Replace with something that is not text is refused; it is not read as "" (which removes what
/// is found).
#[test]
fn a_replacement_that_is_not_text_is_refused() {
    let (mut s, _) = session();
    let snap = (*s.project).clone();
    for with in [json!(7), json!(["x"]), json!(false)] {
        assert!(s.execute("transcript.replace", json!({"query": "um", "with": with})).is_err(), "{with}");
        assert_eq!(*s.project, snap, "{with}");
    }
    s.execute("transcript.replace", json!({"query": "um", "with": ""})).unwrap();
    assert!(!texts(&inspect(&mut s)).contains(&"um".to_string()), "\"\" still removes it");
}

/// Copy over words with no clip on the targeted tracks copies nothing: it says so, and the
/// clipboard keeps what it held, so a Paste does not put back something else.
#[test]
fn copying_words_with_nothing_under_them_is_refused() {
    let (mut s, _) = session();
    s.execute("transcript.copy", json!({"from": 3, "to": 5})).unwrap();
    let held = s.state.clipboard.clone();
    let tracks: Vec<u64> = s.active_sequence().unwrap().all_tracks().map(|t| t.id.0).collect();
    for t in tracks {
        s.execute("timeline.setTargeting", json!({"track": t, "targeted": false})).unwrap();
    }
    assert!(s.execute("transcript.copy", json!({"from": 0, "to": 2})).is_err());
    assert_eq!(s.state.clipboard, held, "the clipboard keeps what it held");
}

/// With no words in the sequence transcript, 0 is after the last word: the paste goes to the
/// playhead. Any other index is still refused.
#[test]
fn pasting_at_word_zero_of_no_words_pastes_at_the_playhead() {
    let (mut s, item) = session();
    s.execute("transcript.copy", json!({"from": 0, "to": 2})).unwrap();
    s.execute("transcript.delete", json!({"items": [item.0]})).unwrap();
    assert!(super::sequence_words(&s).is_empty());
    let playhead = s.playhead();
    assert!(s.execute("transcript.paste", json!({"at": 1})).is_err());
    let r = s.execute("transcript.paste", json!({"at": 0})).unwrap();
    assert_eq!(r["start"].as_i64(), Some(playhead.0));
}

/// Filler marks are not read, so a transcript of nothing else has no captions: Create Captions
/// says so and adds no empty caption track.
#[test]
fn captions_from_filler_marks_only_are_refused() {
    let (mut s, item) = session();
    let mark = filmcraft_project::transcript::FILLER_MARK;
    let words: Vec<Value> = s.project.transcripts[&item].words.iter().map(|w| json!({"text": mark, "start": w.start.0, "end": w.end.0})).collect();
    s.execute("transcript.set", json!({"item": item.0, "transcript": {"words": words}})).unwrap();
    let tracks = s.active_sequence().unwrap().caption_tracks.len();
    assert!(s.execute("transcript.createCaptions", json!({})).is_err());
    assert_eq!(s.active_sequence().unwrap().caption_tracks.len(), tracks, "no caption track");
}

/// A selection that holds a clip twice reaches its words twice. Two different corrections of
/// those words are refused (one would be dropped while the correction said it was made); the
/// same correction of both is made once.
#[test]
fn correcting_the_same_clip_words_twice_differently_is_refused() {
    let (mut s, item) = session();
    s.execute("transcript.copy", json!({"from": 0, "to": 2})).unwrap();
    s.execute("transcript.paste", json!({"at": 6})).unwrap();
    assert_eq!(texts(&inspect(&mut s)), ["Hello", "um", "world.", "Second", "speaker", "here.", "Hello", "um", "world."]);
    let snap = (*s.project).clone();
    for text in ["Hey um world. Second speaker here. Hi um world.", "Hello um world. Second speaker here. Hi there."] {
        assert!(s.execute("transcript.editText", json!({"from": 0, "to": 8, "text": text})).is_err(), "{text}");
        assert_eq!(*s.project, snap, "{text}");
    }
    s.execute("transcript.editText", json!({"from": 0, "to": 8, "text": "Hey um world. Second speaker here. Hey um world."})).unwrap();
    assert_eq!(texts(&inspect(&mut s)), ["Hey", "um", "world.", "Second", "speaker", "here.", "Hey", "um", "world."]);
    assert_eq!(s.project.transcripts[&item].words[0].text, "Hey");
}

/// Replace takes the last query word the search matched by: "speak ?" finds "speaker" by
/// "speak", so what follows "speak" stays.
#[test]
fn replace_skips_a_query_word_without_letters() {
    let (mut s, _) = session();
    s.execute("transcript.replace", json!({"query": "speak ?", "with": "talk"})).unwrap();
    assert!(texts(&inspect(&mut s)).contains(&"talker".to_string()));
}

/// Giving words the speaker they already have changes nothing: a paragraph joined by hand across
/// a pause stays joined.
#[test]
fn reassigning_the_same_speaker_keeps_a_join() {
    let (mut s, _) = session();
    let gap = json!({"paragraphGapSeconds": 1.0});
    s.execute("transcript.mergeParagraphs", json!({"from": 2, "to": 3, "paragraphGapSeconds": 1.0})).unwrap();
    let joined = s.execute("transcript.inspect", gap.clone()).unwrap();
    assert_eq!(joined["paragraphs"].as_array().unwrap().len(), 1, "joined across the 1.2 s pause");
    let speaker = joined["words"][3]["speaker"].clone();
    s.execute("transcript.setSpeaker", json!({"from": 3, "to": 3, "speaker": speaker})).unwrap();
    let after = s.execute("transcript.inspect", gap).unwrap();
    assert_eq!(after["paragraphs"].as_array().unwrap().len(), 1, "still joined");
}

/// A word on a lower track can last through words of a higher one, so the words' middles are not
/// in order. A section is still the words from the first to the last whose middle is inside the
/// marker, never a word before them whose middle is outside.
#[test]
fn a_section_over_words_out_of_middle_order_is_the_words_inside_it() {
    use filmcraft_edit::transcript::SeqWord;
    use filmcraft_project::{ClipId, Label, Marker, MarkerId, MarkerKind};
    let word = |i: usize, a: i64, b: i64| SeqWord {
        text: format!("w{i}"),
        start: Tick(a),
        end: Tick(b),
        clip: ClipId(1),
        item: ItemId(1),
        index: i,
        track: 0,
        speaker: None,
        confidence: 1.0,
        para: None,
    };
    // middles 10, 5, 7
    let words = [word(0, 0, 20), word(1, 4, 6), word(2, 6, 8)];
    let marker = |start: i64, end: i64| Marker {
        url: String::new(),
        author: String::new(),
        custom_color: None,
        id: MarkerId(1),
        start: Tick(start),
        duration: Tick(end - start),
        name: String::new(),
        comment: String::new(),
        kind: MarkerKind::Comment,
        color: Label::Green,
    };
    assert_eq!(super::sections::words_of(&words, &marker(4, 8)), Some((1, 2)));
    assert_eq!(super::sections::words_of(&words, &marker(6, 11)), Some((0, 2)), "one stretch: the word between is in it");
    assert_eq!(super::sections::words_of(&words, &marker(11, 30)), None);
    let all = super::sections::sections(&words, &[marker(4, 8)]);
    assert_eq!((all[0].from, all[0].to), (1, 2));
}

/// A marker that begins inside its first word: going to the section puts the playhead on the
/// frame that word starts on, and Next goes on from there to the section after it, not to the
/// same one again.
#[test]
fn next_section_goes_on_past_a_marker_that_begins_inside_a_word() {
    let (mut s, _) = session();
    let rate = s.sequence_rate();
    let words = super::sequence_words(&s);
    let fd = rate.frame_duration();
    // three frames into "Second" (its middle is later), over "Second speaker here."
    let at = rate.snap(words[3].start) + Tick(3 * fd.0);
    assert!(at < Tick(words[3].start.0 + (words[3].end.0 - words[3].start.0) / 2));
    let frames = (words[5].end - at).0 / fd.0 + 1;
    let m = s.execute("markers.add", json!({"time": at.0, "durationFrames": frames, "name": "Answer"})).unwrap();
    s.execute("playhead.set", json!({"time": 0})).unwrap();
    let first = s.execute("transcript.goToSection", json!({})).unwrap();
    assert_eq!(first["section"]["marker"], m["marker"]);
    assert_eq!(first["section"]["from"], 3);
    assert_eq!(s.playhead(), rate.snap(words[3].start));
    let again = s.execute("transcript.goToSection", json!({})).unwrap();
    assert_ne!(again["section"]["marker"], m["marker"], "not the same section again: {again}");
}

/// Going to a section of a clip that is not the one in the Source monitor: that clip opens at its
/// start, so its first section is the next one, wherever the other clip's playhead is.
#[test]
fn a_clips_sections_are_stepped_through_from_its_start_when_another_clip_is_open() {
    let (mut s, a) = session();
    let b = s.active_sequence().unwrap().audio_tracks[0].items[1].item;
    assert_ne!(a, b);
    let sec = |x: f64| Tick::from_seconds_f64(x).0;
    let words: Vec<Value> =
        [("One", 0.5, 0.8), ("two", 0.8, 1.1), ("three.", 1.1, 1.5)].iter().map(|(w, x, y)| json!({"text": w, "start": sec(*x), "end": sec(*y)})).collect();
    s.execute("transcript.set", json!({"item": b.0, "transcript": {"words": words}})).unwrap();
    let mark = s.execute("transcript.markSection", json!({"item": b.0, "from": 0, "to": 2})).unwrap();
    // the other clip in the Source monitor, its playhead late in it
    s.execute("source.open", json!({"item": a.0})).unwrap();
    s.execute("source.setPlayhead", json!({"time": sec(4.0)})).unwrap();
    let r = s.execute("transcript.goToSection", json!({"item": b.0})).unwrap();
    assert_eq!(r["section"]["marker"], mark["marker"], "{r}");
    assert_eq!(s.state.source_item, Some(b));
}

/// A first word exactly as long as a section name can be is the name whole: no space is counted
/// before the first word.
#[test]
fn a_first_word_that_just_fits_is_the_whole_section_name() {
    let w = |t: &str| filmcraft_edit::transcript::SeqWord {
        text: t.into(),
        start: Tick::ZERO,
        end: Tick::ZERO,
        clip: filmcraft_project::ClipId(0),
        item: ItemId(0),
        index: 0,
        track: 0,
        speaker: None,
        confidence: 1.0,
        para: None,
    };
    let word = "a".repeat(48);
    assert_eq!(super::sections::name_from(&[w(&word)]), word);
    assert_eq!(super::sections::name_from(&[w(&word), w("more")]), format!("{word}…"));
}

/// A word of a clip that a higher track hides is not in the run of its neighbours: a correction
/// or a speaker change of the words around it leaves it alone.
#[test]
fn a_run_of_clip_words_never_takes_in_a_hidden_word() {
    use filmcraft_edit::transcript::SeqWord;
    let w = |index: usize| SeqWord {
        text: format!("w{index}"),
        start: Tick(index as i64 * 10),
        end: Tick(index as i64 * 10 + 9),
        clip: filmcraft_project::ClipId(7),
        item: ItemId(3),
        index,
        track: 1,
        speaker: None,
        confidence: 1.0,
        para: None,
    };
    // media words 0 and 2 shown, 1 hidden
    let words = [w(0), w(2), w(3)];
    let runs = super::edits::runs(&words, 0, 2);
    assert_eq!(runs.iter().map(|r| (r.lo, r.hi, r.len)).collect::<Vec<_>>(), [(0, 0, 1), (2, 3, 2)]);
}

#[test]
fn words_outside_the_clip_mark_nothing_in_the_source_monitor() {
    let (mut s, item) = session();
    let view = crate::clip_ops::source_view(&s, item).unwrap();
    let mut t = (*s.project.transcripts[&item]).clone();
    let past = view.end + Tick::from_seconds_f64(10.0);
    t.words.push(Word::new("later", past, past + Tick::from_seconds_f64(0.5)));
    s.execute("transcript.set", json!({"item": item.0, "transcript": serde_json::to_value(&t).unwrap()})).unwrap();
    let (marks, playhead) = (crate::clip_ops::source_view(&s, item).map(|v| (v.mark_in, v.mark_out)), s.state.source_playhead);
    assert!(s.execute("transcript.selectSource", json!({"item": item.0, "from": 6})).is_err());
    assert_eq!(crate::clip_ops::source_view(&s, item).map(|v| (v.mark_in, v.mark_out)), marks, "no marks were set");
    assert_eq!(s.state.source_playhead, playhead);
}

#[test]
fn a_segment_without_a_list_of_words_is_refused() {
    let (mut s, item) = session();
    let before = s.project.transcripts[&item].clone();
    let path = temp("no-words.json");
    let file = json!({"language": "en-us", "speakers": [], "segments": [{"start": 0.0, "duration": 1.0, "words": "Hello world"}]});
    std::fs::write(&path, file.to_string()).unwrap();
    assert!(s.execute("transcript.import", json!({"item": item.0, "path": path})).is_err());
    assert_eq!(s.project.transcripts[&item], before);
}

#[test]
fn a_paragraph_joined_across_speakers_goes_out_one_paragraph_a_speaker() {
    let (mut s, item) = session();
    let mut t = (*s.project.transcripts[&item]).clone();
    // "um world." is the second speaker, joined to "Hello" by hand
    t.words[1].speaker = Some(1);
    t.words[1].para = Some(false);
    t.words[2].speaker = Some(1);
    s.execute("transcript.set", json!({"item": item.0, "transcript": serde_json::to_value(&t).unwrap()})).unwrap();
    let path = temp("joined.json");
    let r = s.execute("transcript.exportFile", json!({"path": path, "item": item.0})).unwrap();
    let v: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    // one paragraph by hand ("Second" follows within the paragraph gap), two speakers in it
    assert_eq!(v["segments"].as_array().unwrap().len(), 2);
    assert_eq!(r["paragraphs"], 2);
    s.execute("transcript.import", json!({"item": item.0, "path": path})).unwrap();
    let back = &s.project.transcripts[&item];
    let names = |t: &Transcript| t.words.iter().map(|w| t.speaker_name(w)).collect::<Vec<_>>();
    assert_eq!(names(back), names(&t), "each word keeps its speaker");
}

#[test]
fn a_word_merged_in_next_to_a_filler_mark_keeps_clear_of_it() {
    let (mut s, item) = session();
    let mut t = (*s.project.transcripts[&item]).clone();
    t.words[1].text = filmcraft_project::transcript::FILLER_MARK.into();
    s.execute("transcript.set", json!({"item": item.0, "transcript": serde_json::to_value(&t).unwrap()})).unwrap();
    // "Hello world." around the mark becomes three words: they share the time from "Hello" to
    // "world.", the mark's time in it
    s.execute("transcript.mergeText", json!({"item": item.0, "text": "Hi there friend. Second speaker here."})).unwrap();
    let after = &s.project.transcripts[&item];
    let mark = after.words.iter().find(|w| w.text == filmcraft_project::transcript::FILLER_MARK).unwrap();
    assert_eq!((mark.start, mark.end), (t.words[1].start, t.words[1].end), "the mark keeps its time");
    for w in after.words.iter().filter(|w| ["Hi", "there", "friend."].contains(&w.text.as_str())) {
        assert!(w.end <= mark.start || w.start >= mark.end, "{w:?} overlaps the mark {mark:?}");
        assert!(w.start < w.end, "{w:?}");
    }
}

/// Words replaced one for one across a cut stay in their own clips: "world." (the first clip) and
/// "Second" (the second) corrected to "red blue" give "red" to the first clip and "blue" to the
/// second, each in the time of the word it replaces.
#[test]
fn a_word_for_word_correction_across_a_cut_keeps_each_word_in_its_clip() {
    let (mut s, item) = session();
    let cut = inspect(&mut s)["words"][3]["start"].as_i64().unwrap() - Tick::from_seconds_f64(0.5).0;
    s.execute("sequence.addEditAllTracks", json!({"time": cut})).unwrap();
    let before = inspect(&mut s);
    assert_ne!(before["words"][2]["clip"], before["words"][3]["clip"]);
    s.execute("transcript.editText", json!({"from": 2, "to": 3, "text": "red blue"})).unwrap();
    let v = inspect(&mut s);
    assert_eq!(texts(&v), ["Hello", "um", "red", "blue", "speaker", "here."]);
    for i in [2, 3] {
        assert_eq!(v["words"][i]["clip"], before["words"][i]["clip"], "word {i}");
        assert_eq!((&v["words"][i]["start"], &v["words"][i]["end"]), (&before["words"][i]["start"], &before["words"][i]["end"]), "word {i}");
    }
    s.project.transcripts[&item].check().unwrap();
}

/// Pasting before a word that starts more than half a frame past a frame goes to the frame at or
/// before its start, where cutting that word would start: never a frame inside the word.
#[test]
fn pasting_before_a_word_that_starts_late_in_a_frame_does_not_split_it() {
    let (mut s, item) = session();
    let rate = s.sequence_rate();
    let frame = rate.frame_duration();
    // "Second" starts seven tenths of a frame past a frame
    let v = inspect(&mut s);
    let seq = Tick(v["words"][3]["start"].as_i64().unwrap());
    let late = rate.snap(seq) + Tick(frame.0 * 7 / 10);
    let mut t = (*s.project.transcripts[&item]).clone();
    t.words[3].start += late - seq;
    s.execute("transcript.set", json!({"item": item.0, "transcript": serde_json::to_value(&t).unwrap()})).unwrap();
    let start = Tick(inspect(&mut s)["words"][3]["start"].as_i64().unwrap());
    assert_eq!(start, late);
    assert!(rate.snap_nearest(start) > start, "the nearest frame is inside the word");
    s.execute("transcript.copy", json!({"from": 0})).unwrap();
    let r = s.execute("transcript.paste", json!({"at": 3})).unwrap();
    let at = Tick(r["start"].as_i64().unwrap());
    assert_eq!(at, rate.snap(start), "the frame the word's own range starts on");
    let v = inspect(&mut s);
    assert!(v["words"].as_array().unwrap().iter().any(|w| w["text"] == "Second" && Tick(w["start"].as_i64().unwrap()) >= at), "{v}");
}

/// Renaming a speaker in one clip's transcript renames it there only. An `item` that names no
/// transcript, or is not an item id, is refused: read as absent, the rename would go to every
/// transcript.
#[test]
fn renaming_a_speaker_of_one_clip_leaves_the_other_transcripts() {
    let (mut s, a) = session();
    let b = s.active_sequence().unwrap().audio_tracks[0].items[1].item;
    assert_ne!(a, b);
    // the same speakers in the other clip's transcript
    let t = serde_json::to_value(&*s.project.transcripts[&a]).unwrap();
    s.execute("transcript.set", json!({"item": b.0, "transcript": t})).unwrap();
    let names = |s: &Session, i: ItemId| s.project.transcripts[&i].speakers.iter().map(|k| k.name.clone()).collect::<Vec<_>>();
    let (before_a, before_b) = (names(&s, a), names(&s, b));
    assert!(before_a.contains(&"Speaker 1".to_string()) && before_b.contains(&"Speaker 1".to_string()));

    s.execute("transcript.renameSpeaker", json!({"item": b.0, "speaker": "Speaker 1", "name": "Ann"})).unwrap();
    assert_eq!(names(&s, a), before_a, "the other clip keeps its Speaker 1");
    assert_eq!(names(&s, b)[0], "Ann");
    s.execute("edit.undo", json!({})).unwrap();

    let unknown = 999_999;
    for item in [json!(unknown), json!(b.0.to_string()), json!(1.5)] {
        assert!(s.execute("transcript.renameSpeaker", json!({"item": item, "speaker": "Speaker 1", "name": "Ann"})).is_err(), "{item}");
        assert_eq!((names(&s, a), names(&s, b)), (before_a.clone(), before_b.clone()), "{item}");
    }
}

/// A clip's current word is read from the Source monitor's playhead only while that clip is open
/// there: with another clip open, the clip has no current word.
#[test]
fn a_clip_not_in_the_source_monitor_has_no_current_word() {
    let (mut s, a) = session();
    let b = s.active_sequence().unwrap().audio_tracks[0].items[1].item;
    assert_ne!(a, b);
    let sec = |x: f64| Tick::from_seconds_f64(x).0;
    let words: Vec<Value> = [("One", 0.5, 0.8), ("two.", 0.8, 1.1)].iter().map(|(w, x, y)| json!({"text": w, "start": sec(*x), "end": sec(*y)})).collect();
    s.execute("transcript.set", json!({"item": b.0, "transcript": {"words": words}})).unwrap();
    s.execute("source.open", json!({"item": b.0})).unwrap();
    s.execute("source.setPlayhead", json!({"time": sec(0.6)})).unwrap();
    assert_eq!(s.execute("transcript.inspect", json!({"item": b.0})).unwrap()["current"], 0, "open: the word under its playhead");
    // the other clip open, its playhead at the same time
    s.execute("source.open", json!({"item": a.0})).unwrap();
    s.execute("source.setPlayhead", json!({"time": sec(0.6)})).unwrap();
    assert!((sec(0.5)..sec(0.8)).contains(&s.state.source_playhead.0), "inside \"One\" in the other clip's time too");
    assert_eq!(s.execute("transcript.inspect", json!({"item": b.0})).unwrap()["current"], Value::Null);
}

/// A `fillers` list that is not a list of words is refused: read as absent, Remove Filler Words
/// would remove every default filler instead of the ones named.
#[test]
fn a_malformed_filler_list_is_refused() {
    let (mut s, _) = session();
    let snap = (*s.project).clone();
    for fillers in [json!("like"), json!(["like", 1]), json!([null]), json!({"like": true})] {
        let args = json!({"fillers": fillers});
        assert!(s.execute("transcript.removeFillers", args.clone()).is_err(), "removeFillers accepted {args}");
        assert_eq!(*s.project, snap, "removeFillers changed the project on {args}");
        assert!(s.execute("transcript.findFillers", args.clone()).is_err(), "findFillers accepted {args}");
    }
    // a list of words, or none given, are as before
    assert_eq!(s.execute("transcript.findFillers", json!({"fillers": ["like"]})).unwrap()["fillers"].as_array().map_or(0, Vec::len), 0);
    assert_eq!(s.execute("transcript.findFillers", json!({"fillers": null})).unwrap()["fillers"].as_array().unwrap().len(), 1, "\"um\"");
    assert_eq!(s.execute("transcript.findFillers", json!({})).unwrap()["fillers"].as_array().unwrap().len(), 1, "\"um\"");
}

/// A join made by hand between two selected words stays when both get the same speaker, whether
/// or not a cut lies between them: the speaker does not change at the join, only at the
/// selection's edges.
#[test]
fn a_join_between_two_selected_runs_given_one_speaker_stays() {
    let (mut s, item) = session();
    // "world." and "Second" joined by hand across the 1.2 s pause (the paragraph is the first
    // speaker's)
    s.execute("transcript.mergeParagraphs", json!({"from": 2, "to": 3, "paragraphGapSeconds": 1.0})).unwrap();
    assert_eq!(s.project.transcripts[&item].words[3].para, Some(false));
    // a cut in the pause: the two words are now in two clips, two runs of the same transcript
    let cut = inspect(&mut s)["words"][3]["start"].as_i64().unwrap() - Tick::from_seconds_f64(0.5).0;
    s.execute("sequence.addEditAllTracks", json!({"time": cut})).unwrap();
    let v = inspect(&mut s);
    assert_ne!(v["words"][2]["clip"], v["words"][3]["clip"]);
    s.execute("transcript.setSpeaker", json!({"from": 2, "to": 3, "speaker": "Speaker 2"})).unwrap();
    assert_eq!(s.project.transcripts[&item].words[3].para, Some(false), "still joined");
    let v = s.execute("transcript.inspect", json!({"paragraphGapSeconds": 1.0})).unwrap();
    assert_eq!(
        paragraphs(&v),
        [("Speaker 1".into(), "Hello um".into()), ("Speaker 2".into(), "world. Second".into()), ("Speaker 1".into(), "speaker here.".into())]
    );
    s.project.transcripts[&item].check().unwrap();
}
