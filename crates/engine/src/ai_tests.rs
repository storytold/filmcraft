use std::sync::Arc;

use filmcraft_ai::{AiError, ChatOptions, Llm, Message};
use filmcraft_project::{Transcript, Word};
use filmcraft_speech::FixedTranscriber;
use filmcraft_time::Tick;
use serde_json::json;

use crate::Session;

/// Upper-cases caption lines, or answers a fixed summary; checks the JSON contract the tasks use.
struct Fake;
impl Llm for Fake {
    fn model(&self) -> &str {
        "fake:1b"
    }
    fn chat(&self, m: &[Message], o: &ChatOptions) -> filmcraft_ai::Result<String> {
        assert!(o.json, "tasks must ask for JSON");
        if m[0].content.contains("summarise") {
            return Ok(json!({"summary": "A short greeting.", "topics": ["greeting"]}).to_string());
        }
        let lines: Vec<String> = serde_json::from_str(&m[1].content).map_err(|e| AiError::BadAnswer(e.to_string()))?;
        Ok(json!({"lines": lines.iter().map(|l| l.to_uppercase()).collect::<Vec<_>>()}).to_string())
    }
}

/// The demo project with a transcript on its first A1 clip ("Hello world there.").
fn session() -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let a = &s.active_sequence().unwrap().audio_tracks[0].items[0];
    let (item, sin) = (a.item, a.source_in);
    let mut t = Transcript { language: "en".into(), ..Default::default() };
    for (text, a, b) in [("Hello", 0.2, 0.5), ("world", 0.6, 0.9), ("there.", 1.0, 1.4)] {
        t.words.push(Word::new(text, sin + Tick::from_seconds_f64(a), sin + Tick::from_seconds_f64(b)));
    }
    t.normalize();
    s.transcriber = Some(Arc::new(FixedTranscriber { transcript: t, id: "fixed".into() }));
    s.execute("transcript.generate", json!({"items": [item.0]})).unwrap();
    s
}

#[test]
fn status_reports_the_installed_model() {
    let mut s = session();
    s.llm = Some(Arc::new(Fake));
    let r = s.execute("ai.status", json!({})).unwrap();
    assert_eq!((&r["available"], &r["model"]), (&json!(true), &json!("fake:1b")));
}

#[test]
fn translate_captions_adds_a_track_and_keeps_the_original() {
    let mut s = session();
    s.llm = Some(Arc::new(Fake));
    assert!(s.execute("ai.translateCaptions", json!({"to": "French"})).is_err(), "no captions yet");
    s.execute("transcript.createCaptions", json!({})).unwrap();
    let before = s.active_sequence().unwrap().caption_tracks[0].clone();
    assert!(!before.captions.is_empty());

    assert!(s.execute("ai.translateCaptions", json!({})).is_err(), "`to` is required");
    let r = s.execute("ai.translateCaptions", json!({"to": "fr"})).unwrap();
    assert_eq!(r["captions"], before.captions.len(), "{r}");
    let q = s.active_sequence().unwrap();
    assert_eq!(q.caption_tracks.len(), 2);
    let (new, old) = (&q.caption_tracks[0], &q.caption_tracks[1]);
    assert_eq!(new.language, "fr");
    assert_eq!(new.captions[0].text, before.captions[0].text.to_uppercase());
    assert_eq!(new.captions[0].start, before.captions[0].start, "timing is kept");
    assert_ne!(new.captions[0].id, old.captions[0].id, "caption ids are fresh");
    assert_eq!(old.captions[0].text, before.captions[0].text, "original untouched");

    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(s.active_sequence().unwrap().caption_tracks.len(), 1, "one undo removes the translation");
}

#[test]
fn background_translation_runs_as_a_job_then_applies_from_the_cache() {
    let mut s = session();
    s.llm = Some(Arc::new(Fake));
    s.execute("transcript.createCaptions", json!({})).unwrap();
    let r = s.execute("ai.translateCaptions", json!({"to": "fr", "background": true, "wait": true})).unwrap();
    assert!(r["job"].is_u64(), "{r}");
    assert_eq!(s.active_sequence().unwrap().caption_tracks.len(), 1, "the job alone changes nothing");
    let job = s.jobs.iter().find(|j| Some(j.id) == r["job"].as_u64()).unwrap();
    assert!(job.progress.finished.load(std::sync::atomic::Ordering::Relaxed));
    let r = s.execute("ai.translateCaptions", json!({"to": "fr", "background": true})).unwrap();
    assert!(r["track"].is_u64(), "the cached answer is applied without another job: {r}");
    assert_eq!(s.active_sequence().unwrap().caption_tracks.len(), 2);
}

#[test]
fn background_summary_is_cached_for_the_next_call() {
    let mut s = session();
    s.llm = Some(Arc::new(Fake));
    let r = s.execute("ai.summarizeTranscript", json!({"background": true, "wait": true})).unwrap();
    assert!(r["job"].is_u64(), "{r}");
    let r = s.execute("ai.summarizeTranscript", json!({"background": true})).unwrap();
    assert_eq!(r["summary"], "A short greeting.");
}

#[test]
fn summarize_transcript_uses_the_model() {
    let mut s = session();
    s.llm = Some(Arc::new(Fake));
    let r = s.execute("ai.summarizeTranscript", json!({})).unwrap();
    assert_eq!(r["summary"], "A short greeting.");
    assert_eq!(r["topics"], json!(["greeting"]));
}

#[test]
fn without_a_model_ai_commands_are_disabled() {
    let mut s = session();
    assert!(s.execute("ai.summarizeTranscript", json!({})).is_err() || cfg!(feature = "ai-ollama"));
}
