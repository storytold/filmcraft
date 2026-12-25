use std::sync::Arc;

use filmcraft_media::{FrameRequest, MediaSource, SharedSource};
use serde_json::json;

use crate::Session;
use craft_asr::transcribe::FixedTranscriber;
use filmcraft_project::{ClipId, ItemId, ItemKind, MediaRef, Transcript, Word};
use filmcraft_time::Tick;

/// Keeps transcript resume storage inside a temporary directory for the lifetime of a test.
struct TestResumeRoot {
    _dir: tempfile::TempDir,
}

impl TestResumeRoot {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        crate::transcript_long::TEST_ROOT.with(|root| *root.borrow_mut() = Some(dir.path().to_path_buf()));
        Self { _dir: dir }
    }
}

impl Drop for TestResumeRoot {
    fn drop(&mut self) {
        crate::transcript_long::TEST_ROOT.with(|root| *root.borrow_mut() = None);
    }
}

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

/// A recogniser that holds each run until the test opens it (or the job is cancelled), so a
/// background job is still running while the test changes things.
struct Gate {
    open: Arc<std::sync::atomic::AtomicBool>,
    inner: Arc<dyn craft_asr::transcribe::Transcriber>,
}

impl craft_asr::transcribe::Transcriber for Gate {
    fn id(&self) -> String {
        self.inner.id()
    }
    fn transcribe(
        &self,
        audio: &[f32],
        opts: &craft_asr::transcribe::Options,
        progress: craft_asr::transcribe::ProgressFn,
    ) -> Result<craft_asr::transcribe::Transcript, craft_asr::transcribe::SpeechError> {
        while !self.open.load(std::sync::atomic::Ordering::Acquire) {
            if !progress(0.0, "Waiting") {
                return Err(craft_asr::transcribe::SpeechError::Cancelled);
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        self.inner.transcribe(audio, opts, progress)
    }
}

/// [`session`] with its recogniser held shut; the flag opens it.
fn gated_session() -> (Session, ItemId, Arc<std::sync::atomic::AtomicBool>) {
    let (mut s, item, _) = session();
    let open = Arc::new(std::sync::atomic::AtomicBool::new(false));
    s.transcriber = Some(Arc::new(Gate { open: open.clone(), inner: s.transcriber.clone().unwrap() }));
    (s, item, open)
}

/// Wait (bounded) until the job behind `prog` has finished; fails the test if it doesn't.
fn wait_finished(prog: &filmcraft_export::Progress) {
    wait_finished_with_limit(prog, 1000);
}

fn wait_finished_with_limit(prog: &filmcraft_export::Progress, polls: usize) {
    for _ in 0..polls {
        if prog.finished.load(std::sync::atomic::Ordering::Acquire) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("the background job did not finish");
}

fn progress_of(s: &Session, id: u64) -> Arc<filmcraft_export::Progress> {
    s.jobs.iter().find(|j| j.id == id).expect("the job").progress.clone()
}

/// Wait until the background job `id` has finished, then apply it as a UI frame would.
fn finish_job(s: &mut Session, id: u64) {
    wait_finished(&progress_of(s, id));
    s.poll_persistence();
}

/// `"wait": false` transcribes in a background job (the app): it returns at once with the job,
/// and the transcript is stored, as one undo step, once the job has finished.
#[test]
fn a_background_transcription_stores_its_transcript_when_it_finishes() {
    let (mut s, item, open) = gated_session();
    let undo = s.history.undo.len();
    let r = s.execute("transcript.generate", json!({"items": [item.0], "wait": false})).unwrap();
    let id = r["job"].as_u64().expect("a job");
    assert_eq!(crate::transcript::running_job(&s), Some(id));
    assert!(!s.project.transcripts.contains_key(&item), "nothing stored while it runs");
    open.store(true, std::sync::atomic::Ordering::Release);
    finish_job(&mut s, id);
    assert!(s.project.transcripts.contains_key(&item));
    assert_eq!(s.history.undo.len(), undo + 1, "one undo step");
    assert!(crate::transcript::running_job(&s).is_none());
    let job = s.jobs.iter().find(|j| j.id == id).unwrap();
    assert_eq!(job.progress.done.load(std::sync::atomic::Ordering::Relaxed), job.progress.total.load(std::sync::atomic::Ordering::Relaxed));
}

/// Headless sessions (CLI, MCP, control channel) have no UI frame: the next command stores a
/// finished background transcription.
#[test]
fn a_headless_session_stores_a_background_transcription_on_its_next_command() {
    let (mut s, item, _) = session();
    let id = s.execute("transcript.generate", json!({"items": [item.0], "wait": false})).unwrap()["job"].as_u64().unwrap();
    wait_finished(&progress_of(&s, id));
    s.execute("transcript.inspect", json!({})).unwrap();
    assert!(s.project.transcripts.contains_key(&item));
    assert!(crate::transcript::running_job(&s).is_none());
}

/// A cancelled background transcription, or one whose project was replaced meanwhile, stores
/// nothing.
#[test]
fn a_cancelled_or_outdated_background_transcription_stores_nothing() {
    let (mut s, item, _open) = gated_session();
    let id = s.execute("transcript.generate", json!({"items": [item.0], "wait": false})).unwrap()["job"].as_u64().unwrap();
    s.execute("jobs.cancel", json!({"job": id})).unwrap();
    finish_job(&mut s, id);
    assert!(s.project.transcripts.is_empty(), "cancelled: nothing stored");
    assert!(crate::transcript::running_job(&s).is_none());

    let (mut s, item, open) = gated_session();
    let id = s.execute("transcript.generate", json!({"items": [item.0], "wait": false})).unwrap()["job"].as_u64().unwrap();
    let prog = progress_of(&s, id);
    let transcriber = s.transcriber.clone();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.transcriber = transcriber;
    open.store(true, std::sync::atomic::Ordering::Release);
    // the old job really produced its transcript: only the project check keeps it out
    wait_finished(&prog);
    assert!(prog.error.lock().unwrap().is_none(), "the job succeeded");
    s.poll_persistence();
    assert!(s.project.transcripts.is_empty(), "another project: nothing stored in it");
}

/// A clip whose transcript was set while its transcription ran keeps that transcript, and when
/// nothing is left to store there is no undo step.
#[test]
fn a_transcript_set_meanwhile_is_kept() {
    let (mut s, item, open) = gated_session();
    let id = s.execute("transcript.generate", json!({"items": [item.0], "wait": false})).unwrap()["job"].as_u64().unwrap();
    let mine = Transcript { language: "en".into(), words: vec![Word::new("Mine", Tick::ZERO, Tick::from_seconds_f64(0.5))], ..Default::default() };
    let mine = serde_json::to_value(mine).unwrap();
    s.execute("transcript.set", json!({"item": item.0, "transcript": mine})).unwrap();
    let undo = s.history.undo.len();
    open.store(true, std::sync::atomic::Ordering::Release);
    finish_job(&mut s, id);
    let t = &s.project.transcripts[&item];
    assert_eq!(t.words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>(), ["Mine"], "the set transcript is kept");
    assert_eq!(s.history.undo.len(), undo, "no empty undo step");
    // the job's outcome says so too, not only a toast
    let jobs = s.execute("jobs.list", json!({})).unwrap().to_string();
    assert!(jobs.contains("left as they are"), "{jobs}");
}

/// A transcript set and deleted again while its transcription runs ends as it began, but the user
/// touched it: the deletion stands. An item nobody touched still gets its transcript.
#[test]
fn a_transcript_set_and_deleted_meanwhile_stays_deleted() {
    let (mut s, touched, open) = gated_session();
    let untouched = s
        .active_sequence()
        .unwrap()
        .audio_tracks
        .iter()
        .flat_map(|t| &t.items)
        .filter_map(|c| s.project.resolve_media(c.item).map(|(root, _, _)| root))
        .find(|&m| m != touched)
        .expect("a second media item with audio");
    let id = s.execute("transcript.generate", json!({"items": [touched.0, untouched.0], "wait": false})).unwrap()["job"].as_u64().unwrap();
    let mine = Transcript { language: "en".into(), words: vec![Word::new("Mine", Tick::ZERO, Tick::from_seconds_f64(0.5))], ..Default::default() };
    s.execute("transcript.set", json!({"item": touched.0, "transcript": serde_json::to_value(mine).unwrap()})).unwrap();
    s.execute("transcript.delete", json!({"items": [touched.0]})).unwrap();
    assert!(!s.project.transcripts.contains_key(&touched), "back to no transcript, as when it started");
    open.store(true, std::sync::atomic::Ordering::Release);
    finish_job(&mut s, id);
    assert!(!s.project.transcripts.contains_key(&touched), "the deleted transcript is not brought back");
    assert!(s.project.transcripts.contains_key(&untouched), "the untouched item gets its transcript");
}

/// A file replaced at the same path and reread (`media.refreshChanged`) while its transcription
/// runs keeps the old recording's words off the new one: its media reference didn't change.
#[test]
fn a_file_reread_meanwhile_keeps_the_old_words_off_it() {
    let dir = crate::media_test_util::tmp_dir("transcribe-reread");
    let wav = dir.join("voice.wav");
    let write = |seconds: f32| std::fs::write(&wav, crate::voiceover::write_wav_f32(&vec![0.0; (48_000.0 * seconds) as usize], 48_000)).unwrap();
    write(2.0);
    let mut s = Session::default();
    let r = s.execute("file.import", json!({"paths": [wav.to_string_lossy()]})).unwrap();
    let item = ItemId(r["items"][0].as_u64().unwrap());
    let said = Transcript { language: "en".into(), words: vec![Word::new("Old", Tick::ZERO, Tick::from_seconds_f64(0.5))], ..Default::default() };
    let open = Arc::new(std::sync::atomic::AtomicBool::new(false));
    s.transcriber =
        Some(Arc::new(Gate { open: open.clone(), inner: Arc::new(FixedTranscriber { transcript: crate::transcript::to_asr(said), id: "fixed".into() }) }));
    // the first look only remembers the files
    s.execute("media.refreshChanged", json!({})).unwrap();
    let id = s.execute("transcript.generate", json!({"items": [item.0], "wait": false})).unwrap()["job"].as_u64().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(30));
    write(3.0);
    assert_eq!(s.execute("media.refreshChanged", json!({})).unwrap()["refreshed"], json!([item.0]), "the new file is read");
    open.store(true, std::sync::atomic::Ordering::Release);
    finish_job(&mut s, id);
    assert!(!s.project.transcripts.contains_key(&item), "the old recording's words are not stored on the new one");
    let jobs = s.execute("jobs.list", json!({})).unwrap().to_string();
    assert!(jobs.contains("left as they are"), "{jobs}");
}

/// A speaker renamed in another clip while this one is transcribed again doesn't count as this
/// clip changing.
#[test]
fn a_speaker_renamed_elsewhere_keeps_the_result() {
    let (mut s, item, open) = gated_session();
    let other = s.project.items.values().find(|i| i.id != item && i.as_media().is_some_and(|m| m.info.has_audio())).expect("another audio item").id;
    let with =
        |name: &str| json!({"language": "en", "speakers": [{"name": name}], "words": [{"text": "Hi", "start": 0, "end": 254016000000_i64, "speaker": 0}]});
    s.execute("transcript.set", json!({"item": item.0, "transcript": with("Ann")})).unwrap();
    s.execute("transcript.set", json!({"item": other.0, "transcript": with("Bob")})).unwrap();
    let id = s.execute("transcript.generate", json!({"items": [item.0], "wait": false})).unwrap()["job"].as_u64().unwrap();
    s.execute("transcript.renameSpeaker", json!({"speaker": "Bob", "name": "Rob"})).unwrap();
    open.store(true, std::sync::atomic::Ordering::Release);
    finish_job(&mut s, id);
    assert!(s.project.transcripts[&item].words.iter().any(|w| w.text == "Hello"), "this clip's new transcript is stored");
    assert_eq!(s.project.transcripts[&other].speakers[0].name, "Rob", "the rename stays");
}

/// A Cancel that lands after the recogniser finished stores nothing, and the job says so instead
/// of its "Transcribed" status.
#[test]
fn a_cancel_after_recognition_says_nothing_was_stored() {
    let (mut s, item, open) = gated_session();
    let id = s.execute("transcript.generate", json!({"items": [item.0], "wait": false})).unwrap()["job"].as_u64().unwrap();
    open.store(true, std::sync::atomic::Ordering::Release);
    let prog = progress_of(&s, id);
    wait_finished(&prog);
    prog.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    s.poll_persistence();
    assert!(!s.project.transcripts.contains_key(&item), "nothing stored");
    let jobs = s.execute("jobs.list", json!({})).unwrap().to_string();
    assert!(jobs.contains("nothing was stored"), "{jobs}");
}

/// The same through `jobs.cancel` in a headless session (CLI, MCP, control channel), which stores
/// finished background transcriptions before each command: a Cancel that reaches the session before
/// the transcript is stored still wins (#5573 review).
#[test]
fn jobs_cancel_after_recognition_stores_nothing() {
    let (mut s, item, open) = gated_session();
    let id = s.execute("transcript.generate", json!({"items": [item.0], "wait": false})).unwrap()["job"].as_u64().unwrap();
    open.store(true, std::sync::atomic::Ordering::Release);
    wait_finished(&progress_of(&s, id));
    s.execute("jobs.cancel", json!({"job": id})).unwrap();
    assert!(!s.project.transcripts.contains_key(&item), "the cancel came first");
    let jobs = s.execute("jobs.list", json!({})).unwrap().to_string();
    assert!(!s.project.transcripts.contains_key(&item), "and the next command stores nothing");
    assert!(jobs.contains("nothing was stored"), "{jobs}");
}

/// A transcription that finishes during a dynamic trim is stored once the trim is committed: the
/// trim's live updates re-apply the project from before it and would drop it.
#[test]
fn a_transcription_finishing_during_a_dynamic_trim_is_kept() {
    let (mut s, item, open) = gated_session();
    let id = s.execute("transcript.generate", json!({"items": [item.0], "wait": false})).unwrap()["job"].as_u64().unwrap();
    let clip = s.active_sequence().unwrap().video_tracks[0].items[0].id;
    s.execute("trim.selectEditPoint", json!({"clip": clip.0, "edge": "out", "kind": "roll"})).unwrap();
    s.execute("trim.shuttle", json!({"direction": "forward", "clock": 10.0})).unwrap();
    open.store(true, std::sync::atomic::Ordering::Release);
    wait_finished(&progress_of(&s, id));
    s.poll_persistence();
    s.execute("trim.tick", json!({"clock": 10.5})).unwrap();
    s.execute("trim.shuttleStop", json!({"clock": 11.0})).unwrap();
    s.poll_persistence();
    assert!(s.project.transcripts.contains_key(&item), "stored after the trim");
    assert!(crate::transcript::running_job(&s).is_none());
}

/// A second transcription, in the background or not, is refused while one runs in the background
/// (it would load a second model).
#[test]
fn one_background_transcription_at_a_time() {
    let (mut s, item, open) = gated_session();
    let id = s.execute("transcript.generate", json!({"items": [item.0], "wait": false})).unwrap()["job"].as_u64().unwrap();
    let again = s.execute("transcript.generate", json!({"items": [item.0], "wait": false}));
    assert!(again.unwrap_err().to_string().contains("already running"));
    // a transcription here and now (agents, the CLI, automatic transcription) waits its turn too
    let inline = s.execute("transcript.generate", json!({"items": [item.0]}));
    assert!(inline.unwrap_err().to_string().contains("already running"));
    open.store(true, std::sync::atomic::Ordering::Release);
    finish_job(&mut s, id);
    assert!(s.execute("transcript.generate", json!({"items": [item.0], "wait": false})).is_ok(), "allowed again once it is done");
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
fn generate_rechecks_available_memory_and_shortens_later_parts() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static PROBE_CALLS: AtomicUsize = AtomicUsize::new(0);
    fn changing_probe() -> Option<u64> {
        let call = PROBE_CALLS.fetch_add(1, Ordering::SeqCst);
        Some(if call < 3 { 8_000_000_000 } else { 100_000_000 })
    }

    PROBE_CALLS.store(0, Ordering::SeqCst);
    let dir = tempfile::tempdir().unwrap();
    crate::transcript_long::TEST_ROOT.with(|root| *root.borrow_mut() = Some(dir.path().to_path_buf()));
    let (mut s, _, _) = session();
    let item = s.execute("file.newBarsAndTone", json!({"seconds": 1500.0})).unwrap()["item"].as_u64().unwrap();
    s.prefs.memory.ram_reserved_gb = 0;
    s.memory_probe = Some(changing_probe);
    let recognizer = Arc::new(CountingTranscriber { calls: Default::default(), fail_at: None });
    s.transcriber = Some(recognizer.clone());

    let result = s.execute("transcript.generate", json!({"items": [item], "model": "whisper-small", "mode": "segmented", "partSeconds": 600}));

    assert!(result.is_ok(), "{result:?}");
    assert!(PROBE_CALLS.load(Ordering::SeqCst) >= 4, "initial plan and a new OS sample for each part");
    assert!(recognizer.calls.load(Ordering::SeqCst) > 3, "the later 100 MB reading must shorten parts below the original 600-second cap");
    crate::transcript_long::TEST_ROOT.with(|root| *root.borrow_mut() = None);
}

#[test]
fn generate_stops_with_a_memory_message_when_available_memory_drops_mid_part() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static PROBE_CALLS: AtomicUsize = AtomicUsize::new(0);
    fn falling_probe() -> Option<u64> {
        let call = PROBE_CALLS.fetch_add(1, Ordering::SeqCst);
        Some(if call < 4 { 8_000_000_000 } else { 0 })
    }
    struct SlowTranscriber;
    impl craft_asr::transcribe::Transcriber for SlowTranscriber {
        fn id(&self) -> String {
            "slow-memory-probe".into()
        }
        fn transcribe(
            &self,
            _: &[f32],
            _: &craft_asr::transcribe::Options,
            progress: craft_asr::transcribe::ProgressFn<'_>,
        ) -> Result<craft_asr::transcribe::Transcript, craft_asr::transcribe::SpeechError> {
            std::thread::sleep(std::time::Duration::from_millis(1100));
            if !progress(0.5, "test") {
                return Err(craft_asr::transcribe::SpeechError::Cancelled);
            }
            Ok(craft_asr::transcribe::Transcript::default())
        }
    }

    PROBE_CALLS.store(0, Ordering::SeqCst);
    let dir = tempfile::tempdir().unwrap();
    crate::transcript_long::TEST_ROOT.with(|root| *root.borrow_mut() = Some(dir.path().to_path_buf()));
    let (mut s, _, _) = session();
    let item = s.execute("file.newBarsAndTone", json!({"seconds": 1500.0})).unwrap()["item"].as_u64().unwrap();
    s.prefs.memory.ram_reserved_gb = 0;
    s.memory_probe = Some(falling_probe);
    s.transcriber = Some(Arc::new(SlowTranscriber));

    let result = s.execute("transcript.generate", json!({"items": [item], "model": "whisper-small", "mode": "segmented", "partSeconds": 600}));

    let error = result.unwrap_err().to_string();
    assert!(error.contains("Available memory") && error.contains("Completed segments were saved for resume"), "{error}");
    assert!(!s.project.transcripts.contains_key(&ItemId(item)), "an incomplete transcript must not be applied");
    let resume = s.execute("transcript.plan", json!({"items": [item], "partSeconds": 600})).unwrap()["resume"].clone();
    assert!(resume["doneSeconds"].as_f64().unwrap_or(0.0) > 0.0, "completed segments remain resumable: {resume}");
    crate::transcript_long::TEST_ROOT.with(|root| *root.borrow_mut() = None);
}

#[test]
fn generate_accepts_a_subsecond_last_part_when_its_exact_estimate_fits() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static PROBE_CALLS: AtomicUsize = AtomicUsize::new(0);
    fn probe() -> Option<u64> {
        PROBE_CALLS.fetch_add(1, Ordering::SeqCst);
        Some(crate::transcript_long::need_bytes(8_000, "whisper-small").saturating_sub(crate::transcript_long::need_bytes(0, "whisper-small")))
    }
    PROBE_CALLS.store(0, Ordering::SeqCst);
    let _resume = TestResumeRoot::new();
    let (mut s, _, _) = session();
    let item = s.execute("file.newBarsAndTone", json!({"seconds": 0.5})).unwrap()["item"].as_u64().unwrap();
    s.prefs.memory.ram_reserved_gb = 0;
    s.memory_probe = Some(probe);
    let recognizer = Arc::new(CountingTranscriber { calls: Default::default(), fail_at: None });
    s.transcriber = Some(recognizer.clone());

    let result = s.execute("transcript.generate", json!({"items": [item], "model": "whisper-small", "mode": "segmented", "partSeconds": 600}));

    assert!(result.is_ok(), "the exact final span fits: {result:?}");
    assert_eq!(recognizer.calls.load(Ordering::SeqCst), 1);
}

#[test]
fn generate_rechecks_memory_after_reading_segmented_audio_before_recognition() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static PROBE_CALLS: AtomicUsize = AtomicUsize::new(0);
    fn dropping_probe() -> Option<u64> {
        let call = PROBE_CALLS.fetch_add(1, Ordering::SeqCst);
        Some(if call < 2 { 8_000_000_000 } else { 0 })
    }
    PROBE_CALLS.store(0, Ordering::SeqCst);
    let _resume = TestResumeRoot::new();
    let (mut s, _, _) = session();
    let item = s.execute("file.newBarsAndTone", json!({"seconds": 30.0})).unwrap()["item"].as_u64().unwrap();
    s.prefs.memory.ram_reserved_gb = 0;
    s.memory_probe = Some(dropping_probe);
    let recognizer = Arc::new(CountingTranscriber { calls: Default::default(), fail_at: None });
    s.transcriber = Some(recognizer.clone());

    let result = s.execute("transcript.generate", json!({"items": [item], "model": "whisper-small", "mode": "segmented", "partSeconds": 600}));

    let error = result.unwrap_err().to_string();
    assert!(error.contains("Available memory"), "{error}");
    assert_eq!(recognizer.calls.load(Ordering::SeqCst), 0, "recognition must not start after the post-read check fails");
}

#[test]
fn generate_rechecks_memory_after_reading_whole_audio_before_recognition() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static PROBE_CALLS: AtomicUsize = AtomicUsize::new(0);
    fn dropping_probe() -> Option<u64> {
        let call = PROBE_CALLS.fetch_add(1, Ordering::SeqCst);
        Some(if call < 2 { 8_000_000_000 } else { 0 })
    }
    PROBE_CALLS.store(0, Ordering::SeqCst);
    let _resume = TestResumeRoot::new();
    let (mut s, _, _) = session();
    let item = s.execute("file.newBarsAndTone", json!({"seconds": 30.0})).unwrap()["item"].as_u64().unwrap();
    s.prefs.memory.ram_reserved_gb = 0;
    s.memory_probe = Some(dropping_probe);
    let recognizer = Arc::new(CountingTranscriber { calls: Default::default(), fail_at: None });
    s.transcriber = Some(recognizer.clone());

    let result = s.execute("transcript.generate", json!({"items": [item], "model": "whisper-small", "mode": "whole"}));

    let error = result.unwrap_err().to_string();
    assert!(error.contains("Available memory"), "{error}");
    assert_eq!(recognizer.calls.load(Ordering::SeqCst), 0, "recognition must not start after the post-read check fails");
}

#[test]
fn generate_stops_checkpointing_after_the_first_save_failure() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static PROBE_CALLS: AtomicUsize = AtomicUsize::new(0);
    fn probe() -> Option<u64> {
        let call = PROBE_CALLS.fetch_add(1, Ordering::SeqCst);
        Some(if call < 7 { 8_000_000_000 } else { 0 })
    }
    struct FailingSaveTranscriber {
        calls: AtomicUsize,
        root: std::path::PathBuf,
    }
    impl craft_asr::transcribe::Transcriber for FailingSaveTranscriber {
        fn id(&self) -> String {
            "checkpoint-save-failure".into()
        }
        fn transcribe(
            &self,
            _: &[f32],
            _: &craft_asr::transcribe::Options,
            progress: craft_asr::transcribe::ProgressFn<'_>,
        ) -> Result<craft_asr::transcribe::Transcript, craft_asr::transcribe::SpeechError> {
            match self.calls.fetch_add(1, Ordering::SeqCst) {
                1 => {
                    let key = std::fs::read_dir(&self.root).unwrap().next().unwrap().unwrap().path();
                    std::fs::create_dir(key.join("part-0002.json")).unwrap();
                }
                2 => {
                    let key = std::fs::read_dir(&self.root).unwrap().next().unwrap().unwrap().path();
                    std::fs::remove_dir_all(key.join("part-0002.json")).unwrap();
                }
                _ => {}
            }
            let _ = progress(1.0, "test");
            Ok(craft_asr::transcribe::Transcript::default())
        }
    }

    PROBE_CALLS.store(0, Ordering::SeqCst);
    let dir = tempfile::tempdir().unwrap();
    crate::transcript_long::TEST_ROOT.with(|root| *root.borrow_mut() = Some(dir.path().to_path_buf()));
    let (mut s, _, _) = session();
    let item = s.execute("file.newBarsAndTone", json!({"seconds": 2400.0})).unwrap()["item"].as_u64().unwrap();
    s.prefs.memory.ram_reserved_gb = 0;
    s.memory_probe = Some(probe);
    s.transcriber = Some(Arc::new(FailingSaveTranscriber { calls: AtomicUsize::new(0), root: dir.path().to_path_buf() }));

    let result = s.execute("transcript.generate", json!({"items": [item], "model": "whisper-small", "mode": "segmented", "partSeconds": 600}));

    let error = result.unwrap_err().to_string();
    assert!(error.contains("Completed segments were saved for resume"), "{error}");
    let resume = s.execute("transcript.plan", json!({"items": [item], "partSeconds": 600})).unwrap()["resume"].clone();
    let done = resume["doneSeconds"].as_f64().unwrap_or(0.0);
    assert!(done > 0.0 && done <= 600.0, "only the saved prefix should remain resumable: {resume}");
    crate::transcript_long::TEST_ROOT.with(|root| *root.borrow_mut() = None);
}

#[test]
fn project_only_transcription_does_not_checkpoint_outside_the_project() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static PROBE_CALLS: AtomicUsize = AtomicUsize::new(0);
    fn pressure_after_reading() -> Option<u64> {
        let call = PROBE_CALLS.fetch_add(1, Ordering::SeqCst);
        Some(match call {
            0 | 1 => 20_000_000_000,
            2..=4 => 120_000_000,
            _ => 0,
        })
    }

    PROBE_CALLS.store(0, Ordering::SeqCst);
    let dir = tempfile::tempdir().unwrap();
    crate::transcript_long::TEST_ROOT.with(|root| *root.borrow_mut() = Some(dir.path().to_path_buf()));
    let (mut s, _, _) = session();
    let item = s.execute("file.newBarsAndTone", json!({"seconds": 900.0})).unwrap()["item"].as_u64().unwrap();
    s.prefs.media_analysis.cache_results = "project".into();
    s.prefs.memory.ram_reserved_gb = 0;
    s.memory_probe = Some(pressure_after_reading);
    s.transcriber = Some(Arc::new(CountingTranscriber { calls: Default::default(), fail_at: None }));

    let error =
        s.execute("transcript.generate", json!({"items": [item], "model": "whisper-small", "mode": "whole", "partSeconds": 600})).unwrap_err().to_string();

    assert!(error.contains("Available memory") && error.contains("No completed segments were checkpointed"), "{error}");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0, "project-only mode must not write resume data under app data");
    crate::transcript_long::TEST_ROOT.with(|root| *root.borrow_mut() = None);
}

#[test]
fn a_later_memory_refusal_keeps_earlier_completed_items() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static PROBE_CALLS: AtomicUsize = AtomicUsize::new(0);
    fn pressure_on_second_item() -> Option<u64> {
        let call = PROBE_CALLS.fetch_add(1, Ordering::SeqCst);
        Some(if call < 4 { 20_000_000_000 } else { 0 })
    }

    PROBE_CALLS.store(0, Ordering::SeqCst);
    let _resume = TestResumeRoot::new();
    let (mut s, _, _) = session();
    let first = s.execute("file.newBarsAndTone", json!({"seconds": 30.0})).unwrap()["item"].as_u64().unwrap();
    let second = s.execute("file.newBarsAndTone", json!({"seconds": 30.0})).unwrap()["item"].as_u64().unwrap();
    s.prefs.memory.ram_reserved_gb = 0;
    s.memory_probe = Some(pressure_on_second_item);
    s.transcriber = Some(Arc::new(CountingTranscriber { calls: Default::default(), fail_at: None }));

    let result = s.execute("transcript.generate", json!({"items": [first, second], "model": "whisper-small", "mode": "whole"}));

    let result = result.expect("one memory refusal should not discard earlier completed items");
    assert_eq!(result["items"][0]["item"], first);
    assert_eq!(result["skipped"], json!([second]));
    assert!(result["errors"][0].as_str().unwrap().contains("Available memory"), "{result}");
    assert!(s.project.transcripts.contains_key(&ItemId(first)), "the earlier completed transcript is applied");
    assert!(!s.project.transcripts.contains_key(&ItemId(second)), "the refused item is not applied");
}

#[test]
fn a_memory_refusal_in_a_later_range_keeps_the_existing_transcript() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static PROBE_CALLS: AtomicUsize = AtomicUsize::new(0);
    fn pressure_after_first_range() -> Option<u64> {
        let call = PROBE_CALLS.fetch_add(1, Ordering::SeqCst);
        Some(if call < 3 { 20_000_000_000 } else { 0 })
    }

    PROBE_CALLS.store(0, Ordering::SeqCst);
    let _resume = TestResumeRoot::new();
    let (mut s, _, _) = session();
    let item = ItemId(s.execute("file.newBarsAndTone", json!({"seconds": 30.0})).unwrap()["item"].as_u64().unwrap());
    let sequence = s.state.active_sequence.unwrap();
    let template = s.active_sequence().unwrap().audio_tracks[0].items[0].clone();
    let first_clip = ClipId(Arc::make_mut(&mut s.project).alloc_id());
    let second_clip = ClipId(Arc::make_mut(&mut s.project).alloc_id());
    let mut first = template.clone();
    first.id = first_clip;
    first.item = item;
    first.start = Tick::ZERO;
    first.duration = Tick::from_seconds_f64(5.0);
    first.source_in = Tick::ZERO;
    let mut second = first.clone();
    second.id = second_clip;
    second.start = Tick::from_seconds_f64(10.0);
    second.source_in = Tick::from_seconds_f64(10.0);
    let project = Arc::make_mut(&mut s.project);
    let sequence = project.sequence_mut(sequence).unwrap();
    sequence.audio_tracks[0].items = vec![first, second];
    sequence.mark_in = Some(Tick::ZERO);
    sequence.mark_out = Some(Tick::from_seconds_f64(20.0));
    let old = Transcript { language: "en".into(), words: vec![Word::new("keep original", Tick::ZERO, Tick::from_seconds_f64(1.0))], ..Default::default() };
    s.execute("transcript.set", json!({"item": item.0, "transcript": old})).unwrap();
    s.prefs.media_analysis.cache_results = "mediaCache".into();
    s.prefs.memory.ram_reserved_gb = 0;
    s.memory_probe = Some(pressure_after_first_range);
    s.transcriber = Some(Arc::new(CountingTranscriber { calls: Default::default(), fail_at: None }));

    let result = s.execute("transcript.generate", json!({"items": [item.0], "inOut": true, "mode": "whole"}));

    assert_eq!(s.project.transcripts[&item].words[0].text, "keep original", "a completed first range must not replace the old transcript: {result:?}");
    let refused = result.as_ref().is_err_and(|error| error.to_string().to_ascii_lowercase().contains("memory"))
        || result.as_ref().is_ok_and(|value| {
            value["errors"]
                .as_array()
                .is_some_and(|errors| errors.iter().any(|error| error.as_str().unwrap_or_default().to_ascii_lowercase().contains("memory")))
        });
    assert!(refused, "{result:?}");
}

#[test]
fn a_successful_item_does_not_remove_a_refused_items_shared_checkpoint() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static PROBE_CALLS: AtomicUsize = AtomicUsize::new(0);
    fn pressure_after_first_item() -> Option<u64> {
        let call = PROBE_CALLS.fetch_add(1, Ordering::SeqCst);
        Some(match call {
            0..=2 => 20_000_000_000,
            3 => 500_000_000,
            4..=5 => 2_000_000_000,
            6 => 2_000_000_000,
            _ => 0,
        })
    }

    PROBE_CALLS.store(0, Ordering::SeqCst);
    let _resume = TestResumeRoot::new();
    let (mut s, _, _) = session();
    let first = s.execute("file.newBarsAndTone", json!({"seconds": 60.0 * 60.0})).unwrap()["item"].as_u64().unwrap();
    let second = s.execute("file.newBarsAndTone", json!({"seconds": 60.0 * 60.0})).unwrap()["item"].as_u64().unwrap();
    let shared_media = match &s.project.item(ItemId(first)).unwrap().kind {
        ItemKind::Media(media) => media.clone(),
        _ => panic!("the fixture must be media"),
    };
    Arc::make_mut(&mut s.project).item_mut(ItemId(second)).unwrap().kind = ItemKind::Media(shared_media);
    assert_eq!(
        crate::transcript::test_audio_source_identity(&s, ItemId(first)).unwrap(),
        crate::transcript::test_audio_source_identity(&s, ItemId(second)).unwrap()
    );
    s.prefs.media_analysis.cache_results = "mediaCache".into();
    s.prefs.memory.ram_reserved_gb = 0;
    s.memory_probe = Some(pressure_after_first_item);
    s.transcriber = Some(Arc::new(CountingTranscriber { calls: Default::default(), fail_at: None }));

    let result = s.execute("transcript.generate", json!({"items": [first, second], "model": "whisper-small", "mode": "whole", "partSeconds": 600}));

    assert!(result.is_ok(), "the earlier completed item remains available: {result:?}");
    assert_eq!(result.as_ref().unwrap()["skipped"], json!([second]));
    let plan = s.execute("transcript.plan", json!({"items": [second], "partSeconds": 600})).unwrap();
    assert!(plan["resume"]["doneSeconds"].as_f64().unwrap_or(0.0) > 0.0, "the refused item's shared checkpoint remains: {plan}");
}

#[test]
fn a_loaded_transcriber_does_not_shrink_the_initial_segment_plan_for_its_model() {
    use std::sync::atomic::Ordering;
    struct Counter(Arc<std::sync::atomic::AtomicUsize>);
    impl craft_asr::transcribe::Transcriber for Counter {
        fn id(&self) -> String {
            "counting".into()
        }
        fn transcribe(
            &self,
            _: &[f32],
            _: &craft_asr::transcribe::Options,
            _: craft_asr::transcribe::ProgressFn<'_>,
        ) -> Result<craft_asr::transcribe::Transcript, craft_asr::transcribe::SpeechError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(craft_asr::transcribe::Transcript::default())
        }
    }
    fn available() -> Option<u64> {
        Some(500_000_000)
    }

    let _resume = TestResumeRoot::new();
    let (mut s, _, _) = session();
    let item = s.execute("file.newBarsAndTone", json!({"seconds": 120.0})).unwrap()["item"].as_u64().unwrap();
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    s.transcriber = Some(Arc::new(Counter(calls.clone())));
    s.memory_probe = Some(available);
    s.prefs.memory.ram_reserved_gb = 0;

    s.execute("transcript.generate", json!({"items": [item], "mode": "segmented"})).unwrap();

    assert!(calls.load(Ordering::SeqCst) < 10, "a resident model must not force one-second chunks");
}

#[test]
fn another_store_instance_keeps_its_newer_shared_checkpoint() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("shared");
    let first = crate::transcript_long::Store::at(path.clone());
    let total = 30 * 48_000;
    first.save_part(total, "en", 0, 10 * 48_000, &Transcript::default()).unwrap();
    let second = crate::transcript_long::Store::at(path);
    second.save_part(total, "en", 10 * 48_000, 20 * 48_000, &Transcript::default()).unwrap();

    first.remove();

    assert_eq!(second.load(total).map(|resumed| resumed.next_start), Some(20 * 48_000));
}

#[test]
fn a_store_does_not_remove_a_checkpoint_advanced_by_its_observed_instance() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("shared");
    let writer = crate::transcript_long::Store::at(path.clone());
    let total = 30 * 48_000;
    writer.save_part(total, "en", 0, 10 * 48_000, &Transcript::default()).unwrap();
    let cleanup = crate::transcript_long::Store::at(path);

    writer.save_part(total, "en", 10 * 48_000, 20 * 48_000, &Transcript::default()).unwrap();
    cleanup.remove();

    assert_eq!(writer.load(total).map(|resumed| resumed.next_start), Some(20 * 48_000));
}

/// The same long recording transcribed in the background (`"wait": false`, the app): the job reads
/// it in pieces too, and its transcript is stored when the job finishes.
#[test]
fn a_background_transcription_reads_a_long_recording_in_pieces() {
    let (mut s, _, _) = session();
    let item = s.execute("file.newBarsAndTone", json!({"seconds": 75.0 * 60.0})).unwrap()["item"].as_u64().unwrap();
    let r = s.execute("transcript.generate", json!({"items": [item], "wait": false})).unwrap();
    assert_eq!(r["errors"], json!([]), "{r}");
    // Generating 75 minutes of stereo audio can outlast the short jobs under coverage.
    // Keep a bounded hang guard and wait for the real completion signal before polling.
    let id = r["job"].as_u64().expect("a job");
    wait_finished_with_limit(&progress_of(&s, id), 12_000);
    s.poll_persistence();
    assert!(s.project.transcripts.contains_key(&ItemId(item)), "stored once the job finished");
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

/// In the background (`"wait": false`) offline audio is refused before a job starts, with the same
/// reason, and the transcript stays.
#[test]
fn a_background_transcription_refuses_offline_audio_before_starting() {
    let (mut s, _, _) = session();
    let item =
        s.execute("file.newOfflineFile", json!({"name": "Offline Take", "seconds": 4, "video": false, "audio": true})).unwrap()["item"].as_u64().unwrap();
    let old = Transcript { language: "en".into(), words: vec![Word::new("keep", Tick::ZERO, Tick::from_seconds_f64(0.5))], ..Default::default() };
    s.execute("transcript.set", json!({"item": item, "transcript": old})).unwrap();

    let error = s.execute("transcript.generate", json!({"items": [item], "wait": false})).unwrap_err().to_string();

    assert!(error.contains("Offline Take") && error.contains("offline"), "{error}");
    assert!(crate::transcript::running_job(&s).is_none(), "no job");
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

/// The same in the background: a run that stops keeps its finished parts, whether it failed or was cancelled once the last part
/// was done, the next one continues from them, and they are removed only when their transcript is stored.
#[test]
fn a_background_segmented_run_keeps_its_parts_until_they_are_stored() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let dir = tempfile::tempdir().unwrap();
    crate::transcript_long::TEST_ROOT.with(|root| *root.borrow_mut() = Some(dir.path().to_path_buf()));
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let item = s.execute("file.newBarsAndTone", json!({"seconds": 25.0 * 60.0})).unwrap()["item"].as_u64().unwrap();
    let run = |s: &mut Session, fail_at: Option<usize>| {
        let t = Arc::new(CountingTranscriber { calls: AtomicUsize::new(0), fail_at });
        s.transcriber = Some(t.clone());
        let r = s.execute("transcript.generate", json!({"items": [item], "mode": "segmented", "partSeconds": 600, "wait": false})).unwrap();
        let id = r["job"].as_u64().expect("a job");
        wait_finished(&progress_of(s, id));
        (id, t.calls.load(Ordering::SeqCst))
    };
    let resume = |s: &mut Session| s.execute("transcript.plan", json!({"items": [item], "partSeconds": 600})).unwrap()["resume"].clone();

    let (_, calls) = run(&mut s, Some(2));
    s.poll_persistence();
    assert_eq!(calls, 2, "the second part deliberately fails");
    assert!(!s.project.transcripts.contains_key(&ItemId(item)), "a partial transcript is not stored");
    let saved = resume(&mut s);
    assert!(saved["doneSeconds"].as_f64().unwrap_or(0.0) > 0.0, "the first part is kept: {saved}");

    let (id, calls) = run(&mut s, None);
    assert_eq!(calls, 2, "continues after the saved part");
    s.execute("jobs.cancel", json!({"job": id})).unwrap();
    s.poll_persistence();
    assert!(!s.project.transcripts.contains_key(&ItemId(item)), "cancelled: nothing is stored");
    assert!(!resume(&mut s).is_null(), "and the finished parts are kept");

    let (_, calls) = run(&mut s, None);
    s.poll_persistence();
    assert_eq!(calls, 0, "every part was already recognised");
    assert_eq!(s.project.transcripts[&ItemId(item)].words.len(), 3, "one word per part");
    assert!(resume(&mut s).is_null(), "the parts are removed once stored");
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
