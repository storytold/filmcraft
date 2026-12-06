use std::sync::Arc;

use filmcraft_media::{FrameRequest, MediaSource, SharedSource};
use serde_json::json;

use crate::Session;
use filmcraft_project::{ItemId, MediaRef, Transcript, Word};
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
fn degraded_speaker_labelling_is_reported_and_visible_in_the_transcript() {
    let (mut s, item, _) = session();
    let source_in = s.active_sequence().unwrap().audio_tracks[0].items[0].source_in;
    let mut transcript = Transcript {
        speakers: vec![filmcraft_project::Speaker { name: "Speaker 1 (speaker labeling degraded: not enough memory for voice features)".into() }],
        ..Default::default()
    };
    let mut word = Word::new("hello", source_in + Tick::from_seconds_f64(0.2), source_in + Tick::from_seconds_f64(0.5));
    word.speaker = Some(0);
    transcript.words.push(word);
    s.transcriber = Some(Arc::new(FixedTranscriber { transcript, id: "test".into() }));

    let report = s.execute("transcript.generate", json!({"items": [item.0]})).unwrap();
    assert_eq!(report["items"][0]["warnings"].as_array().unwrap().len(), 1, "{report}");
    let inspection = s.execute("transcript.inspect", json!({})).unwrap();
    assert!(inspection["speakers"][0].as_str().unwrap().contains("speaker labeling degraded"), "{inspection}");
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
fn plan_reports_items_that_cannot_be_read() {
    let (mut s, _, _) = session();
    let item =
        s.execute("file.newOfflineFile", json!({"name": "Offline Plan", "seconds": 4, "video": false, "audio": true})).unwrap()["item"].as_u64().unwrap();
    let report = s.execute("transcript.plan", json!({"items": [item]})).unwrap();
    assert_eq!(report["items"], json!([]));
    assert_eq!(report["errors"].as_array().unwrap().len(), 1, "{report}");
    assert!(report["errors"][0]["reason"].as_str().unwrap().contains("offline"), "{report}");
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
    let first_identity = crate::transcript::test_item_source_identity(&s, item).unwrap().unwrap();
    assert!(first_identity.starts_with("online-proxy.testproxy|"), "resume identity must name the source providing audio: {first_identity}");

    Arc::make_mut(&mut s.project).item_mut(item).unwrap().as_media_mut().unwrap().proxy = Some(MediaRef::File { path: "replacement-proxy.testproxy".into() });
    let second_identity = crate::transcript::test_item_source_identity(&s, item).unwrap().unwrap();
    assert!(second_identity.starts_with("replacement-proxy.testproxy|"), "a replacement proxy must not reuse the previous parts: {second_identity}");

    let result = s.execute("transcript.generate", json!({"items": [item.0]})).unwrap();
    assert_eq!(result["items"][0]["item"], item.0, "{result}");
    assert_eq!(s.project.transcripts[&item].words[0].text, "Hello");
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
        transcript: Transcript { language: "en".into(), words: vec![Word::new("speech", Tick::ZERO, Tick::from_seconds_f64(0.5))], ..Default::default() },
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

/// A recogniser that returns one word one second into whatever audio it gets, records the length
/// of each piece it was given, and fails on the call numbered `fail_on` (1-based) when set.
struct CountingTranscriber {
    calls: std::sync::Mutex<Vec<usize>>,
    fail_on: Option<usize>,
}

fn ample_memory_for_transcription_test() -> Option<u64> {
    Some(64_000_000_000)
}

impl filmcraft_speech::Transcriber for CountingTranscriber {
    fn id(&self) -> String {
        "counting".into()
    }
    fn transcribe(&self, audio: &[f32], _: &filmcraft_speech::Options, _: filmcraft_speech::ProgressFn) -> Result<Transcript, filmcraft_speech::SpeechError> {
        let mut calls = self.calls.lock().unwrap();
        calls.push(audio.len());
        if self.fail_on == Some(calls.len()) {
            return Err(filmcraft_speech::SpeechError::Model("stopped for the test".into()));
        }
        let mut t = Transcript { language: "ko".into(), source: "counting".into(), ..Default::default() };
        t.words.push(Word::new(format!("part{}", calls.len()), Tick::from_seconds_f64(1.0), Tick::from_seconds_f64(1.5)));
        Ok(t)
    }
}

/// A 25-minute bars-and-tone item transcribed in parts: three parts (10 + 10 + 5 min), each word at
/// its part's start + 1 s, and no resume folder left behind.
#[test]
fn a_long_recording_is_transcribed_in_parts_at_their_offsets() {
    let dir = tempfile::tempdir().unwrap();
    crate::transcript_long::TEST_ROOT.with(|r| *r.borrow_mut() = Some(dir.path().to_path_buf()));
    let (mut s, _, _) = session();
    let item = s.execute("file.newBarsAndTone", json!({"seconds": 25.0 * 60.0})).unwrap()["item"].as_u64().unwrap();
    let counting = Arc::new(CountingTranscriber { calls: Default::default(), fail_on: None });
    s.transcriber = Some(counting.clone());
    let plan = s.execute("transcript.plan", json!({"items": [item]})).unwrap();
    assert_eq!(plan["askUser"], true, "{plan}");
    assert_eq!(plan["reasonCode"], "long", "no memory probe in tests: {plan}");
    assert_eq!(plan["partSeconds"], 600, "unknown memory defaults to ten-minute parts: {plan}");
    assert_eq!(plan["parts"], 3, "25 minutes uses three parts: {plan}");
    s.execute("transcript.generate", json!({"items": [item], "mode": "segmented", "partSeconds": 600})).unwrap();
    let calls = counting.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 3, "{calls:?}");
    let t = &s.project.transcripts[&ItemId(item)];
    let starts: Vec<f64> = t.words.iter().map(|w| w.start.0 as f64 / filmcraft_time::TICKS_PER_SECOND as f64).collect();
    let first_part = calls[0] as f64 / 16_000.0;
    assert!((starts[0] - 1.0).abs() < 1e-6, "{starts:?}");
    assert!((starts[1] - (first_part + 1.0)).abs() < 1e-3, "{starts:?} after a {first_part} s part");
    assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none(), "the resume folder is removed when done");
    crate::transcript_long::TEST_ROOT.with(|r| *r.borrow_mut() = None);
}

/// A run in parts that stops after its first part continues from the second part next time.
#[test]
fn a_stopped_run_in_parts_continues_where_it_stopped() {
    let dir = tempfile::tempdir().unwrap();
    crate::transcript_long::TEST_ROOT.with(|r| *r.borrow_mut() = Some(dir.path().to_path_buf()));
    let (mut s, _, _) = session();
    let item = s.execute("file.newBarsAndTone", json!({"seconds": 25.0 * 60.0})).unwrap()["item"].as_u64().unwrap();
    s.transcriber = Some(Arc::new(CountingTranscriber { calls: Default::default(), fail_on: Some(2) }));
    assert!(s.execute("transcript.generate", json!({"items": [item], "mode": "segmented", "partSeconds": 600})).is_err(), "the second part fails");
    assert!(!s.project.transcripts.contains_key(&ItemId(item)));
    let plan = s.execute("transcript.plan", json!({"items": [item]})).unwrap();
    assert_eq!(plan["reasonCode"], "resume", "{plan}");
    assert!(plan["resume"]["doneSeconds"].as_f64().unwrap() > 9.0 * 60.0, "{plan}");
    s.memory_probe = Some(ample_memory_for_transcription_test);
    let resized = s.execute("transcript.plan", json!({"items": [item]})).unwrap();
    assert!(resized["partSeconds"].as_u64().unwrap() > 600, "memory permits longer parts after restart: {resized}");
    // the same model id, so the same resume folder
    let again = Arc::new(CountingTranscriber { calls: Default::default(), fail_on: None });
    s.transcriber = Some(again.clone());
    // (the id is part of the key: keep it identical)
    s.execute("transcript.generate", json!({"items": [item]})).unwrap();
    let resumed_calls = again.calls.lock().unwrap().clone();
    assert_eq!(resumed_calls.len(), 1, "the remainder fits in one newly larger part");
    assert!(resumed_calls[0] > 600 * 16_000, "resume uses the saved boundary and then the newly larger part size: {resumed_calls:?}");
    let words: Vec<String> = s.project.transcripts[&ItemId(item)].words.iter().map(|w| w.text.clone()).collect();
    assert_eq!(words.len(), 2, "one saved part and one larger resumed part: {words:?}");
    crate::transcript_long::TEST_ROOT.with(|r| *r.borrow_mut() = None);
}

/// Short recordings are planned in one pass without asking.
#[test]
fn a_short_recording_is_planned_in_one_pass() {
    let (mut s, item, _) = session();
    let plan = s.execute("transcript.plan", json!({"items": [item.0]})).unwrap();
    assert_eq!(plan["askUser"], false, "{plan}");
    assert_eq!(plan["recommended"], "whole", "{plan}");
}

/// Parts saved with one speaker limit are not reused with another, and an unknown `mode` is refused.
#[test]
fn resumed_parts_follow_the_speaker_settings_and_mode_is_checked() {
    let dir = tempfile::tempdir().unwrap();
    crate::transcript_long::TEST_ROOT.with(|r| *r.borrow_mut() = Some(dir.path().to_path_buf()));
    let (mut s, _, _) = session();
    let item = s.execute("file.newBarsAndTone", json!({"seconds": 25.0 * 60.0})).unwrap()["item"].as_u64().unwrap();
    s.transcriber = Some(Arc::new(CountingTranscriber { calls: Default::default(), fail_on: Some(2) }));
    let first = json!({"items": [item], "mode": "segmented", "diarize": true, "maxSpeakers": 2});
    assert!(s.execute("transcript.generate", first).is_err());
    let same = s.execute("transcript.plan", json!({"items": [item], "diarize": true, "maxSpeakers": 2})).unwrap();
    assert_eq!(same["reasonCode"], "resume", "{same}");
    let other = s.execute("transcript.plan", json!({"items": [item], "diarize": true, "maxSpeakers": 3})).unwrap();
    assert_ne!(other["reasonCode"], "resume", "{other}");
    let err = s.execute("transcript.generate", json!({"items": [item], "mode": "parts"})).unwrap_err().to_string();
    assert!(err.contains("mode"), "{err}");
    crate::transcript_long::TEST_ROOT.with(|r| *r.borrow_mut() = None);
}
