use std::sync::Arc;

use filmcraft_media::{FrameRequest, MediaSource, SharedSource};
use serde_json::json;

use crate::Session;
use craft_asr::transcribe::FixedTranscriber;
use filmcraft_project::{ItemId, MediaRef, Transcript, Word};
use filmcraft_time::Tick;

struct CountingTranscriber {
    calls: std::sync::atomic::AtomicUsize,
    fail_at: Option<usize>,
}

impl craft_asr::transcribe::Transcriber for CountingTranscriber {
    fn id(&self) -> String {
        "counting".into()
    }

    fn transcribe(
        &self,
        audio: &[f32],
        _: &craft_asr::transcribe::Options,
        progress: craft_asr::transcribe::ProgressFn<'_>,
    ) -> Result<craft_asr::transcribe::Transcript, craft_asr::transcribe::SpeechError> {
        let call = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        if self.fail_at == Some(call) {
            return Err(craft_asr::transcribe::SpeechError::Io("intentional second-part failure".into()));
        }
        progress(0.5, "test");
        let end = craft_asr::transcribe::sample_tick(audio.len().min(8_000) as i64);
        Ok(craft_asr::transcribe::Transcript {
            language: "en".into(),
            words: vec![craft_asr::transcribe::Word::new("part", Tick::ZERO, end)],
            speakers: Vec::new(),
            source: self.id(),
        })
    }
}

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
    s.transcriber = Some(Arc::new(FixedTranscriber { transcript: crate::transcript::to_asr(t), id: "fixed".into() }));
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
    assert_eq!(m["available"], craft_asr::transcribe::available());
    assert!(m["models"].as_array().unwrap().iter().any(|x| x["id"] == "whisper-base"));
}

#[test]
fn generate_without_a_transcriber() {
    let (mut s, item, _) = session();
    s.transcriber = None;
    let e = s.execute("transcript.generate", json!({"items": [item.0], "model": "nope"})).unwrap_err().to_string();
    // a build without speech-to-text says that first: the command is disabled (#97)
    let why = if craft_asr::transcribe::available() { "unknown speech model" } else { "not available in this build" };
    assert!(e.contains(why), "{e}");
    if !craft_asr::transcribe::available() {
        assert!(!s.is_enabled("sequence.transcribe"), "Transcribe Sequence follows transcript.generate");
        let e = s.execute("transcript.generate", json!({"items": [item.0]})).unwrap_err().to_string();
        assert!(e.contains("whisper") && e.contains("not available"), "{e}");
        #[cfg(not(feature = "speech-download"))]
        assert!(s.execute("transcript.downloadModel", json!({})).unwrap_err().to_string().contains("not available"));
    }
    // defaults to the media of the open sequence's audio clips
    s.transcriber = Some(Arc::new(FixedTranscriber { transcript: crate::transcript::to_asr(Transcript::default()), id: "empty".into() }));
    assert!(s.is_enabled("sequence.transcribe"), "an installed recogniser enables Transcribe Sequence");
    let r = s.execute("transcript.generate", json!({})).unwrap();
    assert!(r["items"].as_array().unwrap().len() >= 2, "{r}");
}

/// G19: the model Transcribe needs (Settings ▸ Speech model), disclosed with every licence its
/// publishers state, and none once a host installed its own recogniser. Unknown models are
/// refused, and so is a download of a model that isn't on disk in a build without downloads.
#[test]
fn the_selected_speech_model_and_download_refusals() {
    let mut s = Session::default();
    let (m, installed) = crate::transcript::selected_model(&s).expect("the default model is in the catalogue");
    assert_eq!(m.id, craft_asr::transcribe::models::DEFAULT_MODEL);
    assert!(m.size() > 0);
    assert!(
        !crate::speech_models::licences(m).is_empty() && crate::speech_models::licences(m).iter().all(|l| !l.name.is_empty() && l.url.starts_with("https://")),
        "every licence links its terms"
    );
    assert!(s.execute("transcript.downloadModel", json!({"model": "no-such-model"})).is_err());
    assert!(s.execute("transcript.removeModel", json!({"model": "no-such-model"})).is_err());
    // (a computer that already has it gets `installed` instead, by design)
    if !cfg!(feature = "speech-download") && !installed {
        assert!(s.execute("transcript.downloadModel", json!({"wait": false})).is_err());
        assert!(s.jobs.is_empty(), "no job without downloads");
    }
    s.transcriber = Some(Arc::new(FixedTranscriber { transcript: crate::transcript::to_asr(Transcript::default()), id: "fixed".into() }));
    assert!(crate::transcript::selected_model(&s).is_none(), "an installed recogniser needs no model");
}

/// G19 (#5555 review): a model whose files all have the right size but fail their checksums is
/// damaged. Loading it says so and marks it, the size check before Transcribe then counts it as
/// missing (so the download dialog comes up to replace the file), and clearing the mark (a
/// download or a removal does) counts it again. A removal that fails before deleting anything
/// keeps the mark. A model that is simply missing is not marked.
#[test]
fn a_damaged_model_is_offered_for_download_again() {
    let m = crate::transcript::find_model("whisper-tiny").unwrap();
    let root = std::env::temp_dir().join(format!("filmcraft-damaged-model-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let not_installed = || craft_asr::transcribe::SpeechError::NotInstalled(m.id.into());
    std::fs::create_dir_all(&root).unwrap();
    let missing = crate::transcript::load_error(&root, not_installed()).to_string();
    assert!(missing.contains("not downloaded"), "{missing}");
    assert!(!crate::transcript::damaged(m.id));
    // every file at its size, but zeros: no checksum matches
    let dir = craft_asr::transcribe::models::model_dir(&root, m);
    std::fs::create_dir_all(&dir).unwrap();
    for f in m.files {
        std::fs::File::create(dir.join(f.name)).unwrap().set_len(f.size).unwrap();
    }
    assert!(crate::transcript::present_in(&root, m).1, "complete by size");
    assert!(!craft_asr::transcribe::models::installed(&root, m), "but not by checksum");
    let damaged = crate::transcript::load_error(&root, not_installed()).to_string();
    assert!(damaged.contains("damaged") && damaged.contains("Transcribe again"), "{damaged}");
    assert!(crate::transcript::damaged(m.id));
    assert!(!crate::transcript::present_in(&root, m).1, "Transcribe offers the download");
    // a removal that failed before deleting anything (#5555 review) leaves every file at its
    // size: the mark stays, so the next Transcribe still offers the repair download
    let before = crate::transcript::models_generation();
    crate::transcript::removal_done(&root, m, false);
    assert!(crate::transcript::damaged(m.id), "nothing was deleted: still damaged");
    assert!(!crate::transcript::present_in(&root, m).1, "Transcribe still offers the download");
    assert!(crate::transcript::models_generation() > before, "Settings looks again");
    crate::transcript::set_damaged(m.id, false);
    assert!(crate::transcript::present_in(&root, m).1, "unmarked: complete by size again");
    crate::transcript::set_damaged(m.id, true);
    // a partial failure: a file went, so the size check offers the download without the mark
    std::fs::remove_file(dir.join(m.files[0].name)).unwrap();
    crate::transcript::removal_done(&root, m, false);
    assert!(!crate::transcript::damaged(m.id), "a file went: the mark goes");
    // a removal that worked clears it too
    crate::transcript::set_damaged(m.id, true);
    assert!(crate::speech_models::remove(&root, m).unwrap() > 0);
    crate::transcript::removal_done(&root, m, true);
    assert!(!crate::transcript::damaged(m.id), "removed: the mark goes");
    let _ = std::fs::remove_dir_all(&root);
}

/// G19 (#5573 review): model files that are symbolic links to files of the right size are ready
/// for Transcribe, so it doesn't ask to download a model the engine loads (loading follows links).
/// Settings still counts them as not downloaded, as Remove sees them. A linked file that fails its
/// checksum is damaged, as a regular one is, so Transcribe offers the download.
#[cfg(unix)]
#[test]
fn linked_model_files_are_ready_without_a_download() {
    // not whisper-tiny: another test marks that one damaged meanwhile, and the mark is global
    let m = crate::transcript::find_model("whisper-base").unwrap();
    let root = std::env::temp_dir().join(format!("filmcraft-linked-model-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let elsewhere = root.join("elsewhere");
    let dir = craft_asr::transcribe::models::model_dir(&root, m);
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    assert!(!crate::transcript::ready_in(&root, m), "nothing there yet");
    for f in m.files {
        let target = elsewhere.join(f.name);
        std::fs::File::create(&target).unwrap().set_len(f.size).unwrap();
        std::os::unix::fs::symlink(&target, dir.join(f.name)).unwrap();
    }
    assert!(crate::transcript::ready_in(&root, m), "linked files of the right size are ready");
    assert!(!crate::transcript::present_in(&root, m).1, "Settings doesn't count links as downloaded");
    // the linked files fail their checksums (zeros): loading says the model is damaged and marks it,
    // so Transcribe offers the download instead of counting it ready again (#5573 review)
    let not_installed = craft_asr::transcribe::SpeechError::NotInstalled(m.id.into());
    let e = crate::transcript::load_error(&root, not_installed).to_string();
    assert!(e.contains("damaged"), "{e}");
    assert!(!crate::transcript::ready_in(&root, m), "marked damaged: Transcribe offers the download");
    crate::transcript::set_damaged(m.id, false);
    assert!(crate::transcript::ready_in(&root, m));
    // a link to a file of the wrong size is not
    std::fs::File::create(elsewhere.join(m.files[0].name)).unwrap().set_len(m.files[0].size - 1).unwrap();
    assert!(!crate::transcript::ready_in(&root, m));
    let _ = std::fs::remove_dir_all(&root);
}

/// G19 (#5555 review): marking a model damaged, or clearing the mark, bumps the models
/// generation, so an open Settings page looks at the model again instead of still saying it is
/// downloaded.
#[test]
fn marking_a_model_damaged_refreshes_settings() {
    let id = crate::transcript::find_model("whisper-small").unwrap().id;
    let before = crate::transcript::models_generation();
    crate::transcript::set_damaged(id, true);
    let marked = crate::transcript::models_generation();
    assert!(marked > before, "marked: Settings looks again");
    crate::transcript::set_damaged(id, false);
    assert!(crate::transcript::models_generation() > marked, "cleared: Settings looks again");
}

/// G19 (#2507 review): while a download of a model is running, or still stopping after Cancel, a
/// second download of it is refused (it would write the same `.part` files), and so is removing
/// it. Checked before the disk is looked at, so the result never depends on this computer.
#[test]
fn a_model_still_downloading_is_neither_fetched_again_nor_removed() {
    let mut s = Session::default();
    let id = "whisper-small";
    let guard = crate::transcript::InFlight::start(id).expect("nothing else downloads in tests");
    assert!(crate::transcript::InFlight::start(id).is_none());
    assert!(crate::transcript::downloading(id));
    if cfg!(feature = "speech-download") {
        let e = s.execute("transcript.downloadModel", json!({"model": id, "wait": false})).unwrap_err();
        assert!(e.to_string().contains("still stopping"), "{e}");
        assert!(s.jobs.is_empty(), "no second job");
    }
    let e = s.execute("transcript.removeModel", json!({"model": id})).unwrap_err();
    assert!(e.to_string().contains("still downloading"), "{e}");
    drop(guard);
    assert!(!crate::transcript::downloading(id), "the mark goes with the job");
}

/// Transcribe after a download runs on the clips that were asked for: the targets are named when
/// the request is made, so a selection or sequence change during the download changes nothing.
#[test]
fn a_transcription_waiting_for_a_download_keeps_its_clips() {
    let (mut s, item, _) = session();
    let other = s
        .project
        .items
        .keys()
        .copied()
        .find(|i| *i != item && crate::transcript::pinned_transcription(&s, "transcript.generate", &json!({"item": i.0})).is_some());
    s.state.project_selection = vec![item];
    let (cmd, p) = crate::transcript::pinned_transcription(&s, "transcript.generate", &json!({"language": "en"})).unwrap();
    assert_eq!(cmd, "transcript.generate");
    assert_eq!(p["items"], json!([item.0]), "the selection at the time is named");
    assert_eq!(p["language"], json!("en"), "the other parameters are kept");
    if let Some(o) = other {
        // run the saved command after the selection moved: only the clip named then is transcribed
        s.state.project_selection = vec![o];
        s.execute(&cmd, p.clone()).unwrap();
        assert!(s.project.transcripts.contains_key(&item), "the clip named then is transcribed");
        assert!(!s.project.transcripts.contains_key(&o), "a later selection does not move it");
    }
    // Transcribe Sequence… names the active sequence's audio clips, as running it now would
    let (cmd, q) = crate::transcript::pinned_transcription(&s, "sequence.transcribe", &json!({})).unwrap();
    assert_eq!(cmd, "transcript.generate");
    let seq = s.active_sequence().unwrap();
    for id in q["items"].as_array().unwrap() {
        assert!(seq.audio_tracks.iter().flat_map(|t| &t.items).any(|c| json!(c.item.0) == *id), "{id} is a clip of the sequence");
    }
    assert!(crate::transcript::pinned_transcription(&s, "edit.undo", &json!({})).is_none(), "only transcriptions are pinned");
}

/// A download ending (however it ends) tells the UI to look at the disk again.
#[test]
fn a_download_ending_changes_the_models_generation() {
    let before = crate::transcript::models_generation();
    let guard = crate::transcript::InFlight::start("whisper-base").expect("nothing else downloads whisper-base in these tests");
    drop(guard);
    assert!(crate::transcript::models_generation() > before);
}

/// A recording longer than one audio read allows (the media layer caps a buffer at 512 MB; 75
/// minutes of stereo at 16 kHz is 576 MB) is read in pieces: it used to fail as "none of the
/// clips has audio to transcribe".
#[test]
fn generate_reads_a_long_recording_in_pieces() {
    let (mut s, _, _) = session();
    let r = s.execute("file.newBarsAndTone", json!({"seconds": 75.0 * 60.0})).unwrap();
    let item = r["item"].as_u64().unwrap();
    let r = s.execute("transcript.generate", json!({"items": [item]})).unwrap();
    assert_eq!(r["items"][0]["item"], item, "{r}");
    assert_eq!(r["skipped"], json!([]), "{r}");
}

#[test]
fn generate_refuses_offline_audio_without_replacing_its_transcript() {
    let (mut s, _, _) = session();
    let item =
        s.execute("file.newOfflineFile", json!({"name": "Offline Take", "seconds": 4, "video": false, "audio": true})).unwrap()["item"].as_u64().unwrap();
    let old = Transcript { language: "en".into(), words: vec![Word::new("keep", Tick::ZERO, Tick::from_seconds_f64(0.5))], ..Default::default() };
    s.execute("transcript.set", json!({"item": item, "transcript": old})).unwrap();

    let error = s.execute("transcript.generate", json!({"items": [item]})).unwrap_err().to_string();

    assert!(error.contains("Offline Take") && error.contains("offline"), "{error}");
    assert_eq!(s.project.transcripts[&ItemId(item)].words[0].text, "keep");
}

#[test]
fn generate_uses_an_online_proxy_after_the_original_was_missing() {
    let (mut s, _, _) = session();
    let item = ItemId(
        s.execute("file.newOfflineFile", json!({"name": "Missing Original", "seconds": 4, "video": true, "audio": true})).unwrap()["item"].as_u64().unwrap(),
    );
    {
        let media = Arc::make_mut(&mut s.project).item_mut(item).unwrap().as_media_mut().unwrap();
        media.media = MediaRef::File { path: "missing-original.testav".into() };
        media.offline = false;
    }
    s.services = Arc::new(MissingOriginalWithProxy);
    s.media.register_opener(online_proxy_opener);

    let slate = s.source(item).unwrap();
    assert!(slate.is_offline_slate());
    assert_eq!(s.media.offline_status(item).unwrap().reason, filmcraft_render::offline::OfflineReason::Missing);

    Arc::make_mut(&mut s.project).item_mut(item).unwrap().as_media_mut().unwrap().proxy = Some(MediaRef::File { path: "online-proxy.testproxy".into() });
    s.media.set_use_proxies(true);
    let proxy = s.source(item).unwrap();
    assert!(!proxy.is_offline_slate());
    assert!(s.media.offline_status(item).is_some(), "the original's previous missing status remains cached");

    let proxy_identity = crate::transcript::test_audio_source_identity(&s, item).unwrap().unwrap();
    assert!(proxy_identity.starts_with("online-proxy.testproxy|"), "resume identity must use the audio actually read: {proxy_identity}");
    Arc::make_mut(&mut s.project).item_mut(item).unwrap().as_media_mut().unwrap().proxy = Some(MediaRef::File { path: "replacement-proxy.testproxy".into() });
    let replacement_identity = crate::transcript::test_audio_source_identity(&s, item).unwrap().unwrap();
    assert!(replacement_identity.starts_with("replacement-proxy.testproxy|"), "a changed proxy must not reuse old parts: {replacement_identity}");
    assert_ne!(proxy_identity, replacement_identity);

    let result = s.execute("transcript.generate", json!({"items": [item.0]})).unwrap();
    assert_eq!(result["items"][0]["item"], item.0, "{result}");
    assert_eq!(s.project.transcripts[&item].words[0].text, "Hello");
}

#[test]
fn segmented_generate_resumes_saved_boundaries_and_commits_once() {
    let dir = tempfile::tempdir().unwrap();
    crate::transcript_long::TEST_ROOT.with(|root| *root.borrow_mut() = Some(dir.path().to_path_buf()));
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let item = s.execute("file.newBarsAndTone", json!({"seconds": 25.0 * 60.0})).unwrap()["item"].as_u64().unwrap();
    let store = std::sync::Arc::new(CountingTranscriber { calls: std::sync::atomic::AtomicUsize::new(0), fail_at: Some(2) });
    s.transcriber = Some(store.clone());

    let failed = s.execute("transcript.generate", json!({"items": [item], "mode": "segmented", "partSeconds": 600}));
    assert!(failed.is_err(), "the second part deliberately fails");
    assert!(!s.project.transcripts.contains_key(&ItemId(item)), "a partial transcript must not replace project data");
    assert_eq!(store.calls.load(std::sync::atomic::Ordering::SeqCst), 2);

    let plan = s.execute("transcript.plan", json!({"items": [item], "partSeconds": 600})).unwrap();
    assert_eq!(plan["reasonCode"], "resume", "{plan}");
    assert!(plan["resume"]["doneSeconds"].as_f64().unwrap_or(0.0) > 0.0, "{plan}");

    let retry = std::sync::Arc::new(CountingTranscriber { calls: std::sync::atomic::AtomicUsize::new(0), fail_at: None });
    s.transcriber = Some(retry.clone());
    let result = s.execute("transcript.generate", json!({"items": [item], "mode": "segmented", "partSeconds": 600})).unwrap();
    assert_eq!(result["skipped"], json!([]), "{result}");
    assert_eq!(retry.calls.load(std::sync::atomic::Ordering::SeqCst), 2, "retry starts at the saved boundary");
    let transcript = &s.project.transcripts[&ItemId(item)];
    assert_eq!(transcript.words.len(), 3, "one result per part: {transcript:?}");
    assert!(transcript.words[1].start > Tick::from_seconds_f64(500.0));
    assert!(transcript.words[2].start > Tick::from_seconds_f64(1_000.0));
    let plan_after = s.execute("transcript.plan", json!({"items": [item], "partSeconds": 600})).unwrap();
    assert!(plan_after["resume"].is_null(), "completed store is removed after commit: {plan_after}");
    crate::transcript_long::TEST_ROOT.with(|root| *root.borrow_mut() = None);
}

struct MissingOriginalWithProxy;

impl crate::Services for MissingOriginalWithProxy {
    fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
        if path.ends_with("missing-original.testav") { Err(std::io::Error::new(std::io::ErrorKind::NotFound, path.to_string())) } else { Ok(vec![0]) }
    }

    fn write_file(&self, _: &str, _: &[u8]) -> std::io::Result<()> {
        Ok(())
    }
}

fn online_proxy_opener(name: &str, _: Arc<[u8]>) -> Option<filmcraft_media::Result<SharedSource>> {
    if !name.ends_with(".testproxy") {
        return None;
    }
    let src = filmcraft_media::generators::GeneratorSource::new(
        filmcraft_media::Generator::Demo(filmcraft_media::DemoScene::Aurora),
        64,
        32,
        filmcraft_time::FrameRate::FPS_24,
        Tick::from_seconds_f64(4.0),
    );
    Some(Ok(Arc::new(src)))
}

#[test]
fn generate_keeps_audio_when_only_video_decode_is_unreadable() {
    let (mut s, _, _) = session();
    s.transcriber = Some(Arc::new(FixedTranscriber {
        transcript: crate::transcript::to_asr(Transcript {
            language: "en".into(),
            words: vec![Word::new("speech", Tick::ZERO, Tick::from_seconds_f64(0.5))],
            ..Default::default()
        }),
        id: "fixed".into(),
    }));
    let item = ItemId(
        s.execute("file.newOfflineFile", json!({"name": "Readable Audio", "seconds": 4, "video": true, "audio": true})).unwrap()["item"].as_u64().unwrap(),
    );
    let path = "unsupported-video-with-readable-audio.testav";
    let info = {
        let media = Arc::make_mut(&mut s.project).item_mut(item).unwrap().as_media_mut().unwrap();
        media.media = MediaRef::File { path: path.into() };
        media.offline = false;
        media.info.clone()
    };
    s.services = Arc::new(TestMediaServices);
    s.media.register_opener(unsupported_video_opener);
    assert!(info.has_audio());
    let src = s.source(item).unwrap();

    assert!(src.video_frame(FrameRequest { time: Tick::ZERO, scale: 1.0 }).is_ok());
    assert_eq!(s.media.offline_status(item).unwrap().reason, filmcraft_render::offline::OfflineReason::Unreadable);
    let audio = src.audio(0, 4_000, 16_000).unwrap();
    assert!(audio.channels.iter().flatten().any(|sample| *sample != 0.0), "source audio is readable, not the silent slate fallback");

    let r = s.execute("transcript.generate", json!({"items": [item.0]})).unwrap();
    assert_eq!(r["items"][0]["item"], item.0, "{r}");
    assert_eq!(s.project.transcripts[&item].words[0].text, "speech");
}

struct UnsupportedVideoWithAudio {
    inner: SharedSource,
}

fn unsupported_video_opener(name: &str, _: Arc<[u8]>) -> Option<filmcraft_media::Result<SharedSource>> {
    if !name.ends_with(".testav") {
        return None;
    }
    let inner: SharedSource = Arc::new(filmcraft_media::generators::GeneratorSource::new(
        filmcraft_media::Generator::Demo(filmcraft_media::DemoScene::Aurora),
        64,
        32,
        filmcraft_time::FrameRate::FPS_24,
        Tick::from_seconds_f64(4.0),
    ));
    Some(Ok(Arc::new(UnsupportedVideoWithAudio { inner }) as SharedSource))
}

struct TestMediaServices;

impl crate::Services for TestMediaServices {
    fn read_file(&self, _: &str) -> std::io::Result<Vec<u8>> {
        Ok(vec![0])
    }

    fn write_file(&self, _: &str, _: &[u8]) -> std::io::Result<()> {
        Ok(())
    }
}

impl MediaSource for UnsupportedVideoWithAudio {
    fn info(&self) -> &filmcraft_media::MediaInfo {
        self.inner.info()
    }

    fn video_frame(&self, _: FrameRequest) -> filmcraft_media::Result<Arc<filmcraft_frame::VideoFrame>> {
        Err(filmcraft_media::MediaError::Unsupported("test video codec".into()))
    }

    fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
        self.inner.audio(start, frames, sample_rate)
    }
}
