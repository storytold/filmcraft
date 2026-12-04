//! Local AI commands (`ai.*`): captions translated and transcripts summarised by a language model
//! running on this computer (Ollama; Qwen by default, [`filmcraft_ai`]).
//!
//! The model comes from [`Session::llm`] when a host or a test installed one, else from the Ollama
//! server at `host` (default `OLLAMA_HOST`, else `127.0.0.1:11434`; only loopback is accepted) when
//! the engine feature `ai-ollama` is on. Without either, `ai.*` commands fail with a clear error.

use std::sync::{Arc, Mutex, PoisonError};

use serde_json::{Value, json};

use filmcraft_ai::{AiError, Llm};
use filmcraft_project::{CaptionTrack, ClipId, TrackId};

use crate::commands::{CommandSpec, always, bad, has_seq, str_p};
use crate::{EngineError, Result, Session};

/// Finished background answers, newest last: a command run with `background` starts a job that
/// fills this, and the same command run again reads it (as `tts.render` does for narration).
pub type AiCache = Arc<Mutex<Vec<(String, Value)>>>;

const CACHE_LEN: usize = 8;

fn cache_get(s: &Session, key: &str) -> Option<Value> {
    s.ai_cache.lock().unwrap_or_else(PoisonError::into_inner).iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
}

fn cache_put(c: &AiCache, key: String, v: Value) {
    let mut c = c.lock().unwrap_or_else(PoisonError::into_inner);
    c.retain(|(k, _)| *k != key);
    if c.len() >= CACHE_LEN {
        c.remove(0);
    }
    c.push((key, v));
}

fn ai_err(e: AiError) -> EngineError {
    EngineError::Other(e.to_string())
}

/// Where a call gets its model. Cheap to build and `Send`, so a job can open it off the UI thread
/// (opening Ollama asks the server which models it has).
enum Source {
    Installed(Arc<dyn Llm>),
    #[cfg(feature = "ai-ollama")]
    Ollama {
        host: Option<String>,
        model: Option<String>,
    },
}

impl Source {
    fn open(self) -> Result<Arc<dyn Llm>> {
        match self {
            Source::Installed(l) => Ok(l),
            #[cfg(feature = "ai-ollama")]
            Source::Ollama { host, model } => {
                let o = filmcraft_ai::ollama::Ollama::connect(host.as_deref(), model.as_deref()).map_err(ai_err)?;
                Ok(Arc::new(o))
            }
        }
    }
}

/// The model source for this call: the installed one, else Ollama (feature `ai-ollama`).
fn source(s: &Session, p: &Value) -> Result<Source> {
    if let Some(l) = &s.llm {
        return Ok(Source::Installed(l.clone()));
    }
    #[cfg(feature = "ai-ollama")]
    {
        Ok(Source::Ollama { host: str_p(p, "host").map(str::to_string), model: str_p(p, "model").map(str::to_string) })
    }
    #[cfg(not(feature = "ai-ollama"))]
    {
        let _ = p;
        Err(ai_err(AiError::Unavailable))
    }
}

fn wants_background(p: &Value) -> bool {
    p.get("background").and_then(Value::as_bool).unwrap_or(false)
}

/// Start `work` as a job that stores its answer under `key`; returns `{"job": id}`. With `wait`
/// the job runs before this returns (tests, scripts).
fn start_job(
    s: &mut Session,
    p: &Value,
    label: String,
    key: String,
    work: impl FnOnce() -> std::result::Result<Value, String> + Send + 'static,
) -> Result<Value> {
    let job = crate::narration::new_job(s, label);
    let (prog, res, cache) = (job.progress.clone(), job.result.clone(), s.ai_cache.clone());
    let wait = p.get("wait").and_then(Value::as_bool).unwrap_or(false);
    let id = crate::narration::spawn(s, job, wait, "filmcraft-ai", move || {
        let t0 = web_time::Instant::now();
        *prog.status.lock().unwrap_or_else(PoisonError::into_inner) = "Waiting for the local model…".into();
        let r = work().map(|v| {
            cache_put(&cache, key, v);
            "Done".to_string()
        });
        crate::narration::finish(&prog, &res, r, t0);
    })?;
    Ok(json!({"job": id}))
}

fn can_use_ai(s: &Session) -> std::result::Result<(), String> {
    if s.llm.is_some() || cfg!(feature = "ai-ollama") { Ok(()) } else { Err(AiError::Unavailable.to_string()) }
}

fn has_captions(s: &Session) -> std::result::Result<(), String> {
    can_use_ai(s)?;
    has_seq(s)?;
    if s.active_sequence().is_some_and(|q| q.caption_tracks.iter().any(|t| !t.captions.is_empty())) { Ok(()) } else { Err("there are no captions".into()) }
}

fn has_transcript(s: &Session) -> std::result::Result<(), String> {
    can_use_ai(s)?;
    has_seq(s)?;
    if crate::transcript::sequence_words(s).is_empty() { Err("the sequence has no transcript (Transcribe first)".into()) } else { Ok(()) }
}

/// `ai.status`: whether local AI works and which models are installed.
fn status(s: &mut Session, p: &Value) -> Result<Value> {
    if s.llm.is_some() {
        let name = s.llm.as_ref().map(|l| l.model().to_string());
        return Ok(json!({"available": true, "model": name, "installed": []}));
    }
    #[cfg(feature = "ai-ollama")]
    {
        let host = filmcraft_ai::ollama::resolve_host(str_p(p, "host"));
        Ok(match filmcraft_ai::ollama::list_models(&host) {
            Ok(models) => {
                let chosen = filmcraft_ai::pick_model(str_p(p, "model"), &models).ok();
                json!({
                    "available": chosen.is_some(), "host": host, "model": chosen,
                    "installed": models.iter().map(|m| json!({"name": m.name, "size": m.size})).collect::<Vec<_>>(),
                    "hint": if chosen.is_none() { Some(format!("ollama pull {}", filmcraft_ai::SUGGESTED_MODEL)) } else { None },
                })
            }
            Err(e) => json!({"available": false, "host": host, "error": e.to_string()}),
        })
    }
    #[cfg(not(feature = "ai-ollama"))]
    {
        let _ = p;
        Ok(json!({"available": false, "error": AiError::Unavailable.to_string()}))
    }
}

/// `ai.translateCaptions`: a new caption track with every caption of `track` translated. With
/// `background` and no answer cached yet it starts a job and returns `{"job": id}`; run it again
/// when the job is done to add the track.
fn translate_captions(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "ai.translateCaptions";
    let to = str_p(p, "to").filter(|t| !t.trim().is_empty()).ok_or_else(|| bad(CMD, "`to` (target language) is required"))?.to_string();
    let q = s.active_sequence().ok_or(EngineError::NoSequence)?;
    let src: CaptionTrack = match p.get("track").and_then(Value::as_u64) {
        Some(id) => q.caption_tracks.iter().find(|t| t.id == TrackId(id)).ok_or_else(|| bad(CMD, format!("no caption track {id}")))?,
        None => q.caption_tracks.iter().find(|t| !t.captions.is_empty()).ok_or_else(|| bad(CMD, "there are no captions"))?,
    }
    .clone();
    if src.captions.is_empty() {
        return Err(bad(CMD, "that caption track is empty"));
    }
    let lines: Vec<String> = src.captions.iter().map(|c| c.text.clone()).collect();
    let from = if src.language.is_empty() { None } else { Some(src.language.clone()) };
    let key = format!("translate\u{1e}{to}\u{1e}{}\u{1e}{}\u{1e}{}", from.as_deref().unwrap_or(""), str_p(p, "model").unwrap_or(""), lines.join("\u{1f}"));

    let cached = cache_get(s, &key).and_then(|v| serde_json::from_value::<Vec<String>>(v).ok()).filter(|v| v.len() == lines.len());
    let (translated, model_name) = match cached {
        Some(t) => (t, None),
        None if wants_background(p) => {
            let source = source(s, p)?;
            let (to2, from2) = (to.clone(), from.clone());
            let label = format!("Translating captions to {to}");
            return start_job(s, p, label, key, move || {
                let model = source.open().map_err(|e| e.to_string())?;
                let t = filmcraft_ai::tasks::translate_lines(model.as_ref(), &lines, &to2, from2.as_deref()).map_err(|e| e.to_string())?;
                Ok(json!(t))
            });
        }
        None => {
            // The (slow) model call happens before the edit, so a failure leaves the project untouched.
            let model = source(s, p)?.open()?;
            let t = filmcraft_ai::tasks::translate_lines(model.as_ref(), &lines, &to, from.as_deref()).map_err(ai_err)?;
            (t, Some(model.model().to_string()))
        }
    };
    let name = str_p(p, "name").map(str::to_string).unwrap_or_else(|| format!("{} ({to})", src.name));
    let count = translated.len();
    let tid = s.edit_sequence("Translate Captions", |q, ctx, st| {
        let tid = TrackId(ctx.alloc());
        let mut t = src.clone();
        t.id = tid;
        t.name = name;
        t.language = to;
        for (c, text) in t.captions.iter_mut().zip(translated) {
            c.id = ClipId(ctx.alloc());
            c.text = text;
        }
        q.caption_tracks.insert(0, t);
        st.caption_selection.clear();
        Ok(tid)
    })?;
    Ok(json!({"track": tid.0, "captions": count, "model": model_name}))
}

/// `ai.summarizeTranscript`: a short summary and topic list of the active sequence's transcript.
/// `background` works as for `ai.translateCaptions`.
fn summarize_transcript(s: &mut Session, p: &Value) -> Result<Value> {
    let text = crate::transcript::sequence_words(s).iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ");
    let key = format!("summary\u{1e}{}\u{1e}{text}", str_p(p, "model").unwrap_or(""));
    if let Some(v) = cache_get(s, &key) {
        return Ok(v);
    }
    if wants_background(p) {
        let source = source(s, p)?;
        return start_job(s, p, "Summarizing the transcript".into(), key, move || {
            let model = source.open().map_err(|e| e.to_string())?;
            let r = filmcraft_ai::tasks::summarize(model.as_ref(), &text).map_err(|e| e.to_string())?;
            Ok(json!({"summary": r.summary, "topics": r.topics, "model": model.model()}))
        });
    }
    let model = source(s, p)?.open()?;
    let r = filmcraft_ai::tasks::summarize(model.as_ref(), &text).map_err(ai_err)?;
    Ok(json!({"summary": r.summary, "topics": r.topics, "model": model.model()}))
}

pub fn commands() -> Vec<CommandSpec> {
    let spec = |id, label, menu, params, enabled, run, journal| CommandSpec {
        id,
        label,
        menu,
        shortcut: None,
        params,
        enabled,
        run,
        journal,
        named: crate::commands::NamedKeys::NONE,
    };
    vec![
        spec("ai.status", "Local AI Status", &[], r#"{"host":"127.0.0.1:11434"?,"model":"qwen3:8b"?}"#, always, status, false),
        spec(
            "ai.translateCaptions",
            "Translate Captions…",
            &["Sequence", "Captions"],
            r#"{"to":"French"|"fr","track":id?,"name":str?,"model":str?,"host":str?,"background":bool?,"wait":bool?}"#,
            has_captions,
            translate_captions,
            true,
        ),
        spec(
            "ai.summarizeTranscript",
            "Summarize Transcript",
            &["Sequence", "Transcript"],
            r#"{"model":str?,"host":str?,"background":bool?,"wait":bool?}"#,
            has_transcript,
            summarize_transcript,
            false,
        ),
    ]
}
