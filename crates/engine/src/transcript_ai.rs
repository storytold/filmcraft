//! Local AI Semantic Text-Based Editing (`transcript.*` AI commands & [`TranscriptAi`] trait).
//!
//! Supports:
//! 1. In-process local GGUF LLM (`craft-ai` Qwen3-4B / Qwen3-8B / Qwen2.5-1.5B, consent-gated),
//! 2. Strictly opt-in loopback-only OpenAI-compatible server (`127.0.0.1` / `::1` / `localhost`,
//!    disabled by default), and
//! 3. Zero-download deterministic [`HeuristicTranscriptAi`] + [`craft_ai::HashingEmbedder`]
//!    automatic fallback so every feature works offline out of the box and in `cargo test`.
//!
//! AI never silently mutates a sequence: every editing workflow returns a previewable proposal
//! that compiles to a single-step undoable `filmcraft-edit` operation (and Rough-Cut Assembly
//! always creates a brand-new `Sequence`).

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use craft_ai::embed::{Embedder, HashingEmbedder, cosine_similarity};
use craft_ai::{GenOpts, Provider};
use filmcraft_edit::transcript::{self as tx, RippleOptions, SeqWord};
use filmcraft_edit::transcript_ai::{
    ChapterProposal, RetakeGroup, RetakeTake, RoughCutSpan, apply_chapter_markers, assemble_rough_cut_sequence, compile_chapter_markers,
    compile_retake_removals, detect_retakes_heuristic, validate_retake_groups, validate_rough_cut_spans,
};
use filmcraft_project::ClipId;
use filmcraft_time::{TICKS_PER_SECOND, Tick};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::commands::{CommandSpec, always, bad, f64_p, has_seq, str_p, u64_p};
use crate::{EngineError, Result, Session};

/// Maximum transcript words serialized into a single local LLM prompt (hostile-input bound).
const MAX_PROMPT_WORDS: usize = 3_500;
/// Maximum UTF-8 bytes accepted from a raw LLM response before JSON parsing.
const MAX_LLM_RESPONSE_BYTES: usize = 128 * 1024;
/// Maximum semantic search hits returned per query.
const MAX_SEMANTIC_HITS: usize = 50;

/// Structured summary / show-notes result produced by [`TranscriptAi::summarize`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptSummary {
    pub headline: String,
    pub summary: String,
    pub bullets: Vec<String>,
}

/// One ranked semantic transcript search match.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SemanticHit {
    pub start_word: usize,
    pub end_word: usize,
    pub start_tick: i64,
    pub end_tick: i64,
    pub start_seconds: f64,
    pub end_seconds: f64,
    pub score: f32,
    pub speaker: Option<String>,
    pub snippet: String,
}

/// Backend-agnostic local AI transcript editor trait.
pub trait TranscriptAi: Send + Sync {
    fn id(&self) -> String;
    fn detect_retakes(&self, words: &[SeqWord]) -> std::result::Result<Vec<RetakeGroup>, String>;
    fn propose_rough_cut(&self, words: &[SeqWord], goal: &str, target_seconds: Option<f64>) -> std::result::Result<Vec<RoughCutSpan>, String>;
    fn propose_chapters(&self, words: &[SeqWord]) -> std::result::Result<Vec<ChapterProposal>, String>;
    fn summarize(&self, words: &[SeqWord]) -> std::result::Result<TranscriptSummary, String>;
}

/// Deterministic zero-download local fallback backend. Always available offline.
pub struct HeuristicTranscriptAi;

impl TranscriptAi for HeuristicTranscriptAi {
    fn id(&self) -> String {
        "local-heuristic".into()
    }

    fn detect_retakes(&self, words: &[SeqWord]) -> std::result::Result<Vec<RetakeGroup>, String> {
        Ok(detect_retakes_heuristic(words))
    }

    fn propose_rough_cut(&self, words: &[SeqWord], goal: &str, target_seconds: Option<f64>) -> std::result::Result<Vec<RoughCutSpan>, String> {
        if words.is_empty() {
            return Ok(Vec::new());
        }
        let paras = tx::paragraphs(words, Tick::from_seconds_f64(1.2));
        if paras.is_empty() {
            return Ok(Vec::new());
        }
        let mut embedder = HashingEmbedder::default();
        let texts: Vec<String> = paras.iter().map(|r| join_words(&words[r.clone()])).collect();
        let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
        let q_vec = embedder.embed(&[goal]).map_err(|e| e.to_string())?;
        let p_vecs = embedder.embed(&refs).map_err(|e| e.to_string())?;
        let q = q_vec.first().map(Vec::as_slice).unwrap_or(&[]);

        let mut scored: Vec<(usize, f32)> = p_vecs.iter().enumerate().map(|(i, v)| (i, cosine_similarity(q, v))).collect();
        scored.sort_by(|a, b| b.1.total_cmp(&a.1));

        let budget_secs = target_seconds.filter(|s| s.is_finite() && *s > 0.0).unwrap_or(120.0);
        let mut chosen: Vec<usize> = Vec::new();
        let mut accum_secs = 0.0f64;
        for (idx, score) in scored {
            if !chosen.is_empty() && score <= 0.05 {
                break;
            }
            let r = &paras[idx];
            let dur = ((words[r.end - 1].end - words[r.start].start).0.max(0) as f64) / TICKS_PER_SECOND as f64;
            if !chosen.is_empty() && accum_secs + dur > budget_secs * 1.15 {
                continue;
            }
            chosen.push(idx);
            accum_secs += dur;
            if accum_secs >= budget_secs || chosen.len() >= 12 {
                break;
            }
        }
        if chosen.is_empty() {
            chosen.push(0);
        }
        // Keep chronological narrative flow.
        chosen.sort_unstable();
        let spans: Vec<RoughCutSpan> = chosen
            .into_iter()
            .map(|idx| {
                let r = &paras[idx];
                RoughCutSpan {
                    clip: words[r.start].clip,
                    start_word: r.start,
                    end_word: r.end - 1,
                    rationale: format!("Matches \"{}\" (paragraph {})", goal.trim().chars().take(48).collect::<String>(), idx + 1),
                }
            })
            .collect();
        Ok(validate_rough_cut_spans(words, spans))
    }

    fn propose_chapters(&self, words: &[SeqWord]) -> std::result::Result<Vec<ChapterProposal>, String> {
        if words.is_empty() {
            return Ok(Vec::new());
        }
        let paras = tx::paragraphs(words, Tick::from_seconds_f64(2.0));
        let mut chapters = Vec::new();
        let min_gap = Tick::from_seconds_f64(15.0);
        let mut last_tick: Option<Tick> = None;
        for (idx, r) in paras.iter().enumerate() {
            let start = words[r.start].start;
            if last_tick.is_some_and(|prev| start - prev < min_gap) && paras.len() > 4 {
                continue;
            }
            let title_words: Vec<&str> = words[r.clone()].iter().take(5).map(|w| w.text.as_str()).collect();
            let title = if title_words.is_empty() { format!("Chapter {}", idx + 1) } else { title_words.join(" ") };
            let snippet: String = join_words(&words[r.clone()]).chars().take(160).collect();
            chapters.push(ChapterProposal { start_word: r.start, title, summary: snippet });
            last_tick = Some(start);
            if chapters.len() >= 12 {
                break;
            }
        }
        Ok(chapters)
    }

    fn summarize(&self, words: &[SeqWord]) -> std::result::Result<TranscriptSummary, String> {
        if words.is_empty() {
            return Ok(TranscriptSummary::default());
        }
        let full = join_words(words);
        let sentences: Vec<&str> = full
            .split(['.', '!', '?'])
            .map(str::trim)
            .filter(|s| s.split_whitespace().count() >= 3)
            .collect();
        if sentences.is_empty() {
            let clip: String = full.chars().take(240).collect();
            return Ok(TranscriptSummary { headline: clip.clone(), summary: clip, bullets: Vec::new() });
        }
        // Term-frequency extractive ranking for concise show-notes bullets.
        let mut tf: HashMap<String, usize> = HashMap::new();
        for w in words {
            let n = w.normalized();
            if n.len() >= 4 {
                *tf.entry(n).or_default() += 1;
            }
        }
        let mut scored: Vec<(usize, usize)> = sentences
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let sc: usize = s
                    .split_whitespace()
                    .map(filmcraft_project::transcript::normalize_word)
                    .filter_map(|w| tf.get(&w))
                    .sum();
                (i, sc)
            })
            .collect();
        scored.sort_by_key(|a| std::cmp::Reverse(a.1));
        let mut top_idx: Vec<usize> = scored.into_iter().take(4).map(|(i, _)| i).collect();
        top_idx.sort_unstable();
        let bullets: Vec<String> = top_idx.iter().map(|&i| format!("{}.", sentences[i])).collect();
        let headline = sentences.first().map(|s| format!("{s}.")).unwrap_or_default();
        let summary = bullets.join(" ");
        Ok(TranscriptSummary { headline, summary, bullets })
    }
}

/// Local LLM-backed [`TranscriptAi`] wrapping any [`craft_ai::Provider`] (in-process `LocalGguf`
/// or loopback-only `LocalhostOpenAiCompat`). Falls back gracefully to [`HeuristicTranscriptAi`]
/// if the model returns malformed JSON or empty spans.
pub struct ProviderTranscriptAi {
    provider: Mutex<Box<dyn Provider>>,
    label: String,
}

impl ProviderTranscriptAi {
    pub fn new(provider: Box<dyn Provider>) -> Self {
        let label = provider.name();
        Self { provider: Mutex::new(provider), label }
    }

    fn ask_json(&self, system: &str, prompt: &str, max_tokens: u32) -> std::result::Result<Value, String> {
        let mut guard = self.provider.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let raw = guard
            .complete_with_system(system, prompt, &GenOpts { max_tokens: max_tokens.min(2048), temperature: 0.05 })
            .map_err(|e| e.to_string())?;
        let bounded: String = raw.chars().take(MAX_LLM_RESPONSE_BYTES).collect();
        extract_json_value(&bounded).ok_or_else(|| "model response did not contain valid JSON".into())
    }
}

impl TranscriptAi for ProviderTranscriptAi {
    fn id(&self) -> String {
        self.label.clone()
    }

    fn detect_retakes(&self, words: &[SeqWord]) -> std::result::Result<Vec<RetakeGroup>, String> {
        if words.is_empty() {
            return Ok(Vec::new());
        }
        let indexed = format_indexed_transcript(words, MAX_PROMPT_WORDS);
        let sys = "You are a film editor analyzing a word-indexed transcript for retakes and false starts. Respond ONLY with JSON: {\"groups\":[{\"label\":\"...\",\"takes\":[{\"startWord\":0,\"endWord\":3,\"keep\":false,\"score\":0.3,\"note\":\"false start\"}]}]}. Keep the single cleanest complete take per group.";
        let prompt = format!("Identify repeated takes / false starts in this transcript:\n{indexed}");
        match self.ask_json(sys, &prompt, 1024).and_then(|v| parse_retake_groups(&v)) {
            Ok(groups) => {
                let valid = validate_retake_groups(words, groups);
                if valid.is_empty() { HeuristicTranscriptAi.detect_retakes(words) } else { Ok(valid) }
            }
            Err(_) => HeuristicTranscriptAi.detect_retakes(words),
        }
    }

    fn propose_rough_cut(&self, words: &[SeqWord], goal: &str, target_seconds: Option<f64>) -> std::result::Result<Vec<RoughCutSpan>, String> {
        if words.is_empty() {
            return Ok(Vec::new());
        }
        let indexed = format_indexed_transcript(words, MAX_PROMPT_WORDS);
        let dur_hint = target_seconds.map(|s| format!(" Target total duration: ~{s:.0} seconds.")).unwrap_or_default();
        let sys = "You are a film editor building a rough cut from a word-indexed transcript. Respond ONLY with JSON: {\"spans\":[{\"startWord\":0,\"endWord\":15,\"rationale\":\"short reason\"}]}. Use exact integer word indices from the transcript.";
        let prompt = format!("Goal: {goal}.{dur_hint}\nTranscript:\n{indexed}");
        match self.ask_json(sys, &prompt, 1024).and_then(|v| parse_rough_cut_spans(&v)) {
            Ok(spans) => {
                let valid = validate_rough_cut_spans(words, spans);
                if valid.is_empty() { HeuristicTranscriptAi.propose_rough_cut(words, goal, target_seconds) } else { Ok(valid) }
            }
            Err(_) => HeuristicTranscriptAi.propose_rough_cut(words, goal, target_seconds),
        }
    }

    fn propose_chapters(&self, words: &[SeqWord]) -> std::result::Result<Vec<ChapterProposal>, String> {
        if words.is_empty() {
            return Ok(Vec::new());
        }
        let indexed = format_indexed_transcript(words, MAX_PROMPT_WORDS);
        let sys = "You are a video editor creating chapter markers from a word-indexed transcript. Respond ONLY with JSON: {\"chapters\":[{\"startWord\":0,\"title\":\"Chapter Title\",\"summary\":\"One sentence summary\"}]}.";
        let prompt = format!("Generate chapter markers for this transcript:\n{indexed}");
        match self.ask_json(sys, &prompt, 1024).and_then(|v| parse_chapters(&v)) {
            Ok(ch) if !ch.is_empty() => Ok(ch),
            _ => HeuristicTranscriptAi.propose_chapters(words),
        }
    }

    fn summarize(&self, words: &[SeqWord]) -> std::result::Result<TranscriptSummary, String> {
        if words.is_empty() {
            return Ok(TranscriptSummary::default());
        }
        let text = join_words(&words[..words.len().min(MAX_PROMPT_WORDS)]);
        let sys = "You are a video producer writing concise show notes. Respond ONLY with JSON: {\"headline\":\"...\",\"summary\":\"...\",\"bullets\":[\"...\"]}.";
        let prompt = format!("Summarize this video transcript:\n{text}");
        match self.ask_json(sys, &prompt, 768).and_then(|v| serde_json::from_value::<TranscriptSummary>(v).map_err(|e| e.to_string())) {
            Ok(s) if !s.summary.trim().is_empty() => Ok(s),
            _ => HeuristicTranscriptAi.summarize(words),
        }
    }
}

/// Deterministic mock [`TranscriptAi`] for 100% offline automated tests.
pub struct MockTranscriptAi {
    pub id: String,
    pub retakes: Vec<RetakeGroup>,
    pub rough_cut: Vec<RoughCutSpan>,
    pub chapters: Vec<ChapterProposal>,
    pub summary: TranscriptSummary,
}

impl TranscriptAi for MockTranscriptAi {
    fn id(&self) -> String {
        self.id.clone()
    }
    fn detect_retakes(&self, words: &[SeqWord]) -> std::result::Result<Vec<RetakeGroup>, String> {
        Ok(validate_retake_groups(words, self.retakes.clone()))
    }
    fn propose_rough_cut(&self, words: &[SeqWord], _: &str, _: Option<f64>) -> std::result::Result<Vec<RoughCutSpan>, String> {
        Ok(validate_rough_cut_spans(words, self.rough_cut.clone()))
    }
    fn propose_chapters(&self, _: &[SeqWord]) -> std::result::Result<Vec<ChapterProposal>, String> {
        Ok(self.chapters.clone())
    }
    fn summarize(&self, _: &[SeqWord]) -> std::result::Result<TranscriptSummary, String> {
        Ok(self.summary.clone())
    }
}

/// Defensively extract the first balanced JSON object `{...}` from untrusted LLM output (ignoring
/// markdown code fences or prose preamble).
pub fn extract_json_value(raw: &str) -> Option<Value> {
    if let Ok(v) = serde_json::from_str::<Value>(raw.trim()) {
        return Some(v);
    }
    let bytes = raw.as_bytes();
    let start = bytes.iter().position(|&b| b == b'{')?;
    let mut depth = 0i32;
    let mut in_str = false;
    let mut esc = false;
    for (offset, &b) in bytes[start..].iter().enumerate() {
        if in_str {
            if esc {
                esc = false;
            } else if b == b'\\' {
                esc = true;
            } else if b == b'"' {
                in_str = false;
            }
            continue;
        }
        match b {
            b'"' => in_str = true,
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    let slice = &raw[start..=start + offset];
                    return serde_json::from_str::<Value>(slice).ok();
                }
            }
            _ => {}
        }
    }
    None
}

fn parse_retake_groups(v: &Value) -> std::result::Result<Vec<RetakeGroup>, String> {
    let arr = v.get("groups").and_then(Value::as_array).ok_or_else(|| "missing `groups`".to_string())?;
    let mut out = Vec::new();
    for (idx, g) in arr.iter().enumerate() {
        let label = g.get("label").and_then(Value::as_str).unwrap_or("").to_string();
        let takes_arr = g.get("takes").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
        let takes = takes_arr
            .iter()
            .filter_map(|t| {
                Some(RetakeTake {
                    start_word: t.get("startWord").and_then(Value::as_u64)? as usize,
                    end_word: t.get("endWord").and_then(Value::as_u64)? as usize,
                    keep: t.get("keep").and_then(Value::as_bool).unwrap_or(false),
                    score: t.get("score").and_then(Value::as_f64).unwrap_or(0.5) as f32,
                    note: t.get("note").and_then(Value::as_str).unwrap_or("").to_string(),
                })
            })
            .collect();
        out.push(RetakeGroup { id: idx + 1, label, takes });
    }
    Ok(out)
}

fn parse_rough_cut_spans(v: &Value) -> std::result::Result<Vec<RoughCutSpan>, String> {
    let arr = v.get("spans").and_then(Value::as_array).ok_or_else(|| "missing `spans`".to_string())?;
    let out = arr
        .iter()
        .filter_map(|sp| {
            Some(RoughCutSpan {
                clip: ClipId(0),
                start_word: sp.get("startWord").and_then(Value::as_u64)? as usize,
                end_word: sp.get("endWord").and_then(Value::as_u64)? as usize,
                rationale: sp.get("rationale").and_then(Value::as_str).unwrap_or("").to_string(),
            })
        })
        .collect();
    Ok(out)
}

fn parse_chapters(v: &Value) -> std::result::Result<Vec<ChapterProposal>, String> {
    let arr = v.get("chapters").and_then(Value::as_array).ok_or_else(|| "missing `chapters`".to_string())?;
    let out = arr
        .iter()
        .filter_map(|c| {
            Some(ChapterProposal {
                start_word: c.get("startWord").and_then(Value::as_u64)? as usize,
                title: c.get("title").and_then(Value::as_str)?.to_string(),
                summary: c.get("summary").and_then(Value::as_str).unwrap_or("").to_string(),
            })
        })
        .collect();
    Ok(out)
}

fn join_words(words: &[SeqWord]) -> String {
    let mut s = String::new();
    for (i, w) in words.iter().enumerate() {
        if i > 0 {
            s.push(' ');
        }
        s.push_str(&w.text);
    }
    s
}

fn format_indexed_transcript(words: &[SeqWord], max_words: usize) -> String {
    let mut out = String::new();
    for (i, w) in words.iter().take(max_words).enumerate() {
        if i > 0 {
            out.push(' ');
        }
        let _ = std::fmt::Write::write_fmt(&mut out, format_args!("[{i}]{}", w.text));
    }
    out
}

/// Directory storing local LLM and text-embedding models (`<data dir>/models/ai`).
pub fn ai_models_dir() -> Option<PathBuf> {
    crate::transcript::models_dir().map(|d| d.join("ai"))
}

/// Look up a curated local LLM entry by id for the Settings Model Manager.
pub fn llm_model(id: &str) -> Option<&'static craft_ai::ModelEntry> {
    craft_ai::by_id(id)
}

/// Look up a curated local embedding model entry by id for the Settings Model Manager.
pub fn embedding_model(id: &str) -> Option<&'static craft_ai::EmbeddingModelEntry> {
    craft_ai::embedding_by_id(id)
}

/// Whether `url` strictly targets a loopback host (`127.0.0.1`, `::1`, or `localhost`).
pub fn is_loopback_url(url: &str) -> bool {
    craft_ai::is_loopback_url(url)
}

/// Resolve the active [`TranscriptAi`] backend from `Session`:
/// 1. Explicit host/test override (`Session::transcript_ai`),
/// 2. Opt-in loopback-only localhost server (if enabled in preferences AND valid loopback URL),
/// 3. Installed in-process GGUF model (feature `local-ai`),
/// 4. Zero-download [`HeuristicTranscriptAi`] fallback.
pub fn resolve_backend(s: &Session) -> Arc<dyn TranscriptAi> {
    if let Some(ai) = &s.transcript_ai {
        return ai.clone();
    }
    let ma = &s.prefs.media_analysis;
    #[cfg(not(target_arch = "wasm32"))]
    if ma.ai_localhost_enabled
        && !ma.ai_localhost_model.trim().is_empty()
        && let Ok(p) = craft_ai::LocalhostOpenAiCompat::new(ma.ai_localhost_url.trim(), ma.ai_localhost_model.trim())
    {
        return Arc::new(ProviderTranscriptAi::new(Box::new(p)));
    }
    #[cfg(all(not(target_arch = "wasm32"), feature = "local-ai"))]
    if let Some(dir) = ai_models_dir()
        && let Some(entry) = craft_ai::by_id(&ma.ai_llm_model)
    {
        let gguf = dir.join(entry.file);
        let tok = dir.join(format!("{}.tokenizer.json", entry.id));
        if gguf.is_file()
            && tok.is_file()
            && let Ok(local) = craft_ai::local::LocalGguf::load(entry, &gguf, &tok)
        {
            return Arc::new(ProviderTranscriptAi::new(Box::new(local)));
        }
    }
    Arc::new(HeuristicTranscriptAi)
}

fn resolve_embedder(s: &Session) -> Box<dyn Embedder> {
    #[cfg(all(not(target_arch = "wasm32"), feature = "local-ai"))]
    if let Some(dir) = ai_models_dir()
        && let Some(entry) = craft_ai::embedding_by_id(&s.prefs.media_analysis.ai_embedding_model)
    {
        let model_dir = dir.join(entry.id);
        if let Ok(bert) = craft_ai::embed::LocalBertEmbedder::load(entry, &model_dir) {
            return Box::new(bert);
        }
    }
    let _ = s;
    Box::new(HashingEmbedder::default())
}

/// Rank semantic matches for `query` across `words` using the installed local embedding model (or
/// zero-download [`HashingEmbedder`] fallback).
pub fn semantic_search_words(words: &[SeqWord], query: &str, limit: usize, embedder: &mut dyn Embedder) -> std::result::Result<Vec<SemanticHit>, String> {
    let q_trim = query.trim();
    if words.is_empty() || q_trim.is_empty() {
        return Ok(Vec::new());
    }
    // Chunk transcript into <= 28-word spans respecting paragraph boundaries.
    let paras = tx::paragraphs(words, Tick::from_seconds_f64(1.2));
    let mut chunks: Vec<std::ops::Range<usize>> = Vec::new();
    for p in paras {
        let mut a = p.start;
        while a < p.end {
            let b = (a + 28).min(p.end);
            chunks.push(a..b);
            a = b;
        }
    }
    if chunks.is_empty() {
        return Ok(Vec::new());
    }
    let texts: Vec<String> = chunks.iter().map(|r| join_words(&words[r.clone()])).collect();
    let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
    let q_vecs = embedder.embed(&[q_trim]).map_err(|e| e.to_string())?;
    let c_vecs = embedder.embed(&refs).map_err(|e| e.to_string())?;
    let qv = q_vecs.first().map(Vec::as_slice).unwrap_or(&[]);

    // Also include a gentle exact-token bonus so literal phrases always surface near the top.
    let q_tokens: HashSet<String> = q_trim
        .split_whitespace()
        .map(filmcraft_project::transcript::normalize_word)
        .filter(|w| w.len() >= 2)
        .collect();
    let mut hits: Vec<SemanticHit> = chunks
        .iter()
        .enumerate()
        .map(|(i, r)| {
            let cos = cosine_similarity(qv, &c_vecs[i]);
            let overlap = if q_tokens.is_empty() {
                0.0
            } else {
                let matched = words[r.clone()].iter().filter(|w| q_tokens.contains(&w.normalized())).count();
                (matched as f32 / q_tokens.len() as f32).min(1.0) * 0.25
            };
            let score = (cos + overlap).clamp(0.0, 1.0);
            let st = words[r.start].start;
            let en = words[r.end - 1].end;
            SemanticHit {
                start_word: r.start,
                end_word: r.end - 1,
                start_tick: st.0,
                end_tick: en.0,
                start_seconds: st.0 as f64 / TICKS_PER_SECOND as f64,
                end_seconds: en.0 as f64 / TICKS_PER_SECOND as f64,
                score,
                speaker: words[r.start].speaker.clone(),
                snippet: texts[i].clone(),
            }
        })
        .filter(|h| h.score > 0.05)
        .collect();
    hits.sort_by(|a, b| b.score.total_cmp(&a.score));
    hits.truncate(limit.clamp(1, MAX_SEMANTIC_HITS));
    Ok(hits)
}

// ---------------------------------------------------------------------------------------------
// Engine commands
// ---------------------------------------------------------------------------------------------

fn spec(
    id: &'static str,
    label: &'static str,
    menu: &'static [&'static str],
    params: &'static str,
    enabled: fn(&Session) -> std::result::Result<(), String>,
    run: fn(&mut Session, &Value) -> Result<Value>,
    journal: bool,
) -> CommandSpec {
    CommandSpec { id, label, menu, shortcut: None, params, enabled, run, journal, named: crate::commands::NamedKeys::NONE }
}

fn has_transcript(s: &Session) -> std::result::Result<(), String> {
    has_seq(s)?;
    if crate::transcript::sequence_words(s).is_empty() { Err("the sequence has no transcript (Transcribe first)".into()) } else { Ok(()) }
}

fn ai_models_cmd(s: &mut Session, _: &Value) -> Result<Value> {
    let dir = ai_models_dir();
    let llms: Vec<Value> = craft_ai::MODELS
        .iter()
        .map(|m| {
            let installed = dir.as_deref().is_some_and(|d| d.join(m.file).is_file());
            json!({
                "id": m.id,
                "name": m.name,
                "sizeMb": m.size_mb,
                "minRamGb": m.min_ram_gb,
                "recRamGb": m.rec_ram_gb,
                "license": m.license,
                "langs": m.langs,
                "sha256": m.sha256,
                "installed": installed,
            })
        })
        .collect();
    let embeddings: Vec<Value> = craft_ai::EMBEDDING_MODELS
        .iter()
        .map(|m| {
            let installed = dir.as_deref().is_some_and(|d| {
                let md = d.join(m.id);
                m.files.iter().all(|f| md.join(f.name).is_file())
            });
            json!({
                "id": m.id,
                "name": m.name,
                "dim": m.dim,
                "sizeMb": m.size_mb,
                "minRamGb": m.min_ram_gb,
                "license": m.license,
                "langs": m.langs,
                "installed": installed,
            })
        })
        .collect();
    let backend = resolve_backend(s).id();
    let ma = &s.prefs.media_analysis;
    Ok(json!({
        "activeBackend": backend,
        "localAiCompiled": cfg!(feature = "local-ai"),
        "dir": dir.as_ref().map(|d| d.to_string_lossy().to_string()),
        "localhost": {
            "enabled": ma.ai_localhost_enabled,
            "url": ma.ai_localhost_url,
            "model": ma.ai_localhost_model,
            "isLoopback": craft_ai::is_loopback_url(&ma.ai_localhost_url),
        },
        "llmModels": llms,
        "embeddingModels": embeddings,
    }))
}

fn detect_retakes_cmd(s: &mut Session, _: &Value) -> Result<Value> {
    let words = crate::transcript::sequence_words(s);
    let backend = resolve_backend(s);
    let groups = backend.detect_retakes(&words).map_err(EngineError::Other)?;
    let ranges = compile_retake_removals(&words, &groups, s.sequence_rate());
    let saved_ticks: i64 = ranges.iter().map(|r| r.duration.0).sum();
    let enriched: Vec<Value> = groups
        .iter()
        .map(|g| {
            let takes: Vec<Value> = g
                .takes
                .iter()
                .map(|t| {
                    let snippet = join_words(&words[t.start_word..=t.end_word.min(words.len().saturating_sub(1))]);
                    let st = words.get(t.start_word).map(|w| w.start.0).unwrap_or(0);
                    let en = words.get(t.end_word).map(|w| w.end.0).unwrap_or(st);
                    json!({
                        "startWord": t.start_word,
                        "endWord": t.end_word,
                        "keep": t.keep,
                        "score": t.score,
                        "note": t.note,
                        "text": snippet,
                        "startTick": st,
                        "endTick": en,
                        "startSeconds": st as f64 / TICKS_PER_SECOND as f64,
                        "endSeconds": en as f64 / TICKS_PER_SECOND as f64,
                    })
                })
                .collect();
            json!({ "id": g.id, "label": g.label, "takes": takes })
        })
        .collect();
    Ok(json!({
        "backend": backend.id(),
        "groups": enriched,
        "rejectedRanges": ranges.len(),
        "estimatedSavedSeconds": saved_ticks as f64 / TICKS_PER_SECOND as f64,
    }))
}

fn apply_retake_cleanup_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let words = crate::transcript::sequence_words(s);
    let raw_groups: Vec<RetakeGroup> = match p.get("groups") {
        Some(v) => serde_json::from_value(v.clone()).map_err(|e| bad("transcript.applyRetakeCleanup", format!("invalid `groups`: {e}")))?,
        None => resolve_backend(s).detect_retakes(&words).map_err(EngineError::Other)?,
    };
    let groups = validate_retake_groups(&words, raw_groups);
    let ranges = compile_retake_removals(&words, &groups, s.sequence_rate());
    let n = ranges.len();
    if n == 0 {
        return Ok(json!({"removed": 0, "ticks": 0, "seconds": 0.0}));
    }
    let crossfade_ms = s.prefs.media_analysis.audio_micro_crossfade_ms.min(100);
    let opts = RippleOptions { audio_crossfade: (crossfade_ms > 0).then(|| Tick::from_seconds_f64(crossfade_ms as f64 / 1000.0)) };
    let total = s.edit_sequence("Remove Retakes", |q, ctx, _| Ok(tx::ripple_delete_ranges_with_options(q, ranges, opts, ctx)))?;
    Ok(json!({
        "removed": n,
        "ticks": total.0,
        "seconds": total.0 as f64 / TICKS_PER_SECOND as f64,
    }))
}

fn propose_rough_cut_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let goal = str_p(p, "prompt").map(str::trim).filter(|g| !g.is_empty()).ok_or_else(|| bad("transcript.proposeRoughCut", "`prompt` is required"))?;
    let target_seconds = f64_p(p, "targetSeconds");
    let words = crate::transcript::sequence_words(s);
    let backend = resolve_backend(s);
    let spans = backend.propose_rough_cut(&words, goal, target_seconds).map_err(EngineError::Other)?;
    let rate = s.sequence_rate();
    let mut total_ticks = 0i64;
    let items: Vec<Value> = spans
        .iter()
        .map(|sp| {
            let dur = tx::word_range(&words, sp.start_word, sp.end_word, rate).map(|r| r.duration.0).unwrap_or(0);
            total_ticks += dur;
            let text = join_words(&words[sp.start_word..=sp.end_word.min(words.len().saturating_sub(1))]);
            json!({
                "clip": sp.clip.0,
                "startWord": sp.start_word,
                "endWord": sp.end_word,
                "rationale": sp.rationale,
                "text": text,
                "durationSeconds": dur as f64 / TICKS_PER_SECOND as f64,
            })
        })
        .collect();
    Ok(json!({
        "backend": backend.id(),
        "prompt": goal,
        "spans": items,
        "totalSeconds": total_ticks as f64 / TICKS_PER_SECOND as f64,
    }))
}

fn create_rough_cut_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let words = crate::transcript::sequence_words(s);
    let raw_spans: Vec<RoughCutSpan> = match p.get("spans") {
        Some(v) => serde_json::from_value(v.clone()).map_err(|e| bad("transcript.createRoughCut", format!("invalid `spans`: {e}")))?,
        None => return Err(bad("transcript.createRoughCut", "`spans` is required (preview with transcript.proposeRoughCut first)")),
    };
    let rate = s.sequence_rate();
    let source = s.active_sequence().ok_or(EngineError::NoSequence)?.clone();
    let n = s.project.sequences().count() + 1;
    let name = str_p(p, "name").map(str::trim).filter(|n| !n.is_empty()).map(str::to_string).unwrap_or_else(|| format!("AI Rough Cut {n:02}"));
    let seq_label = s.prefs.labels.defaults.sequence;

    let (new_id, duration_ticks) = s.edit("Create AI Rough Cut", |pr, st| {
        let mut next_id = pr.next_id;
        let mut ctx = filmcraft_edit::EditCtx {
            next_id: &mut next_id,
            media_duration: &|_| None,
            media_start: &|_| Tick::ZERO,
            min_duration: rate.frame_duration(),
        };
        let cut = assemble_rough_cut_sequence(&source, &words, &raw_spans, rate, &mut ctx).map_err(EngineError::Other)?;
        pr.next_id = next_id;
        let dur = cut.duration().0;
        let nid = pr.new_sequence(&name, cut.settings.clone(), 0, 0, None);
        if let Some(it) = pr.item_mut(nid) {
            it.label = seq_label;
        }
        if let Some(slot) = pr.sequence_mut(nid) {
            *slot = cut;
        }
        st.active_sequence = Some(nid);
        if !st.open_sequences.contains(&nid) {
            st.open_sequences.push(nid);
        }
        Ok((nid, dur))
    })?;
    Ok(json!({
        "sequenceItem": new_id.0,
        "name": name,
        "durationTicks": duration_ticks,
        "durationSeconds": duration_ticks as f64 / TICKS_PER_SECOND as f64,
    }))
}

fn semantic_search_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let query = str_p(p, "query").unwrap_or("").trim();
    if query.is_empty() {
        return Ok(json!({"embedder": "none", "hits": []}));
    }
    let limit = u64_p(p, "limit").unwrap_or(15) as usize;
    let words = crate::transcript::sequence_words(s);
    let mut embedder = resolve_embedder(s);
    let emb_id = embedder.id().to_string();
    let hits = semantic_search_words(&words, query, limit, &mut *embedder).map_err(EngineError::Other)?;
    Ok(json!({
        "embedder": emb_id,
        "query": query,
        "hits": hits,
    }))
}

fn propose_chapters_cmd(s: &mut Session, _: &Value) -> Result<Value> {
    let words = crate::transcript::sequence_words(s);
    let backend = resolve_backend(s);
    let chapters = backend.propose_chapters(&words).map_err(EngineError::Other)?;
    let enriched: Vec<Value> = chapters
        .iter()
        .filter_map(|c| {
            let w = words.get(c.start_word)?;
            Some(json!({
                "startWord": c.start_word,
                "startTick": w.start.0,
                "startSeconds": w.start.0 as f64 / TICKS_PER_SECOND as f64,
                "title": c.title,
                "summary": c.summary,
            }))
        })
        .collect();
    Ok(json!({
        "backend": backend.id(),
        "chapters": enriched,
    }))
}

fn apply_chapters_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let words = crate::transcript::sequence_words(s);
    let proposals: Vec<ChapterProposal> = match p.get("chapters") {
        Some(v) => serde_json::from_value(v.clone()).map_err(|e| bad("transcript.applyChapters", format!("invalid `chapters`: {e}")))?,
        None => resolve_backend(s).propose_chapters(&words).map_err(EngineError::Other)?,
    };
    let rate = s.sequence_rate();
    let added = s.edit_sequence("Add AI Chapter Markers", |q, ctx, _| {
        let markers = compile_chapter_markers(&words, &proposals, rate, ctx);
        let count = markers.len();
        apply_chapter_markers(q, markers);
        Ok(count)
    })?;
    Ok(json!({ "added": added }))
}

fn summarize_cmd(s: &mut Session, _: &Value) -> Result<Value> {
    let words = crate::transcript::sequence_words(s);
    let backend = resolve_backend(s);
    let summary = backend.summarize(&words).map_err(EngineError::Other)?;
    Ok(json!({
        "backend": backend.id(),
        "headline": summary.headline,
        "summary": summary.summary,
        "bullets": summary.bullets,
    }))
}

/// All AI Text-Based Editing commands.
pub fn commands() -> Vec<CommandSpec> {
    vec![
        spec("transcript.aiModels", "List Local AI Models", &[], "{}", always, ai_models_cmd, false),
        spec("transcript.detectRetakes", "Detect Retakes (AI)", &["Sequence", "Transcript"], "{}", has_transcript, detect_retakes_cmd, false),
        spec(
            "transcript.applyRetakeCleanup",
            "Remove Rejected Retakes",
            &["Sequence", "Transcript"],
            r#"{"groups":[...]?}"#,
            has_transcript,
            apply_retake_cleanup_cmd,
            true,
        ),
        spec(
            "transcript.proposeRoughCut",
            "Propose AI Rough Cut…",
            &["Sequence", "Transcript"],
            r#"{"prompt":str,"targetSeconds":f?}"#,
            has_transcript,
            propose_rough_cut_cmd,
            false,
        ),
        spec(
            "transcript.createRoughCut",
            "Create AI Rough Cut Sequence",
            &["Sequence", "Transcript"],
            r#"{"name":str?,"spans":[{"clip":id,"startWord":n,"endWord":n,"rationale":str}]}"#,
            has_transcript,
            create_rough_cut_cmd,
            true,
        ),
        spec(
            "transcript.semanticSearch",
            "Semantic Search Transcript",
            &[],
            r#"{"query":str,"limit":n?}"#,
            always,
            semantic_search_cmd,
            false,
        ),
        spec("transcript.proposeChapters", "Propose AI Chapters", &["Sequence", "Transcript"], "{}", has_transcript, propose_chapters_cmd, false),
        spec(
            "transcript.applyChapters",
            "Apply AI Chapter Markers",
            &["Sequence", "Transcript"],
            r#"{"chapters":[{"startWord":n,"title":str,"summary":str}]?}"#,
            has_transcript,
            apply_chapters_cmd,
            true,
        ),
        spec("transcript.summarize", "Summarize Transcript (AI)", &["Sequence", "Transcript"], "{}", has_transcript, summarize_cmd, false),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use filmcraft_project::transcript::{Speaker, Transcript, Word};

    fn seeded_session() -> Session {
        let mut s = Session::default();
        s.execute("file.openDemoProject", json!({})).unwrap();
        let seq = s.active_sequence().unwrap();
        let clip = seq.audio_tracks[0].items[0].clone();
        let item = clip.item;
        let base = clip.source_in;
        let w = |text: &str, a: f64, b: f64| Word {
            text: text.into(),
            start: base + Tick::from_seconds_f64(a),
            end: base + Tick::from_seconds_f64(b),
            speaker: Some(0),
            confidence: 1.0,
        };
        let tr = Transcript {
            language: "en".into(),
            source: "test".into(),
            speakers: vec![Speaker::new("Host")],
            words: vec![
                w("Welcome", 0.2, 0.5),
                w("to", 0.5, 0.7),
                w("the", 0.7, 0.9),
                // pause
                w("Welcome", 1.6, 1.9),
                w("to", 1.9, 2.1),
                w("the", 2.1, 2.3),
                w("FilmCraft", 2.3, 2.7),
                w("product", 2.7, 3.0),
                w("launch.", 3.0, 3.5),
                // pause
                w("Our", 4.6, 4.9),
                w("local", 4.9, 5.2),
                w("AI", 5.2, 5.5),
                w("pipeline", 5.5, 5.9),
                w("runs", 5.9, 6.2),
                w("offline.", 6.2, 6.7),
            ],
        };
        s.edit("Set test transcript", |pr, _| {
            pr.transcripts.insert(item, Arc::new(tr));
            Ok(())
        })
        .unwrap();
        s
    }

    #[test]
    fn extract_json_handles_fences_and_hostile_chatter() {
        let raw = "Sure! Here is the JSON:\n```json\n{\"chapters\":[{\"startWord\":0,\"title\":\"Intro\",\"summary\":\"hi\"}]}\n```\nHope this helps!";
        let v = extract_json_value(raw).unwrap();
        assert_eq!(v["chapters"][0]["title"], "Intro");
        assert!(extract_json_value("no json here at all").is_none());
    }

    #[test]
    fn end_to_end_ai_workflows_are_previewable_and_undoable_offline() {
        let mut s = seeded_session();
        let orig_seq_id = s.state.active_sequence.unwrap();
        let orig_word_count = crate::transcript::sequence_words(&s).len();

        // 1. Semantic search finds concept matches offline.
        let search = s.execute("transcript.semanticSearch", json!({"query": "launching product"})).unwrap();
        let hits = search["hits"].as_array().unwrap();
        assert!(!hits.is_empty());
        assert!(hits[0]["snippet"].as_str().unwrap().contains("launch"));

        // 2. Retake detection + single-step undoable cleanup.
        let retakes = s.execute("transcript.detectRetakes", json!({})).unwrap();
        assert_eq!(retakes["groups"].as_array().unwrap().len(), 1);
        let applied = s.execute("transcript.applyRetakeCleanup", json!({"groups": retakes["groups"]})).unwrap();
        assert_eq!(applied["removed"], 1);
        assert!(crate::transcript::sequence_words(&s).len() < orig_word_count);
        // Undo restores every word cleanly.
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(crate::transcript::sequence_words(&s).len(), orig_word_count);

        // 3. Prompted rough cut creates a NEW sequence without touching the original.
        let proposal = s.execute("transcript.proposeRoughCut", json!({"prompt": "product launch", "targetSeconds": 10.0})).unwrap();
        assert!(!proposal["spans"].as_array().unwrap().is_empty());
        let created = s.execute("transcript.createRoughCut", json!({"name": "Launch Highlight", "spans": proposal["spans"]})).unwrap();
        let new_seq_id = created["sequenceItem"].as_u64().unwrap();
        assert_ne!(new_seq_id, orig_seq_id.0);
        assert_eq!(s.state.active_sequence.unwrap().0, new_seq_id);
        // Undo removes the newly created sequence and restores the original as active.
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(s.state.active_sequence.unwrap(), orig_seq_id);

        // 4. Chapters + Summary.
        let ch = s.execute("transcript.proposeChapters", json!({})).unwrap();
        assert!(!ch["chapters"].as_array().unwrap().is_empty());
        let res = s.execute("transcript.applyChapters", json!({"chapters": ch["chapters"]})).unwrap();
        assert!(res["added"].as_u64().unwrap() >= 1);
        assert!(!s.active_sequence().unwrap().markers.is_empty());
        s.execute("edit.undo", json!({})).unwrap();

        let sum = s.execute("transcript.summarize", json!({})).unwrap();
        assert!(!sum["summary"].as_str().unwrap().is_empty());
    }
}
