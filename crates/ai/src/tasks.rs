//! Tasks on top of [`Llm`]: caption translation and transcript summary.

use serde_json::Value;

use crate::{AiError, ChatOptions, Llm, Message, Result};

/// Caption lines sent in one request. Small enough for an 8B model to keep line count exact.
pub const BATCH: usize = 30;

/// The longest transcript sent to the model, in characters (about 6 000 tokens).
pub const MAX_TRANSCRIPT_CHARS: usize = 24_000;

/// Drop Qwen3 `<think>…</think>` reasoning and a surrounding Markdown code fence.
pub fn clean_answer(raw: &str) -> String {
    let mut s = raw.trim().to_string();
    while let (Some(a), Some(b)) = (s.find("<think>"), s.find("</think>")) {
        if b < a {
            break;
        }
        s.replace_range(a..b + "</think>".len(), "");
    }
    let s = s.trim();
    let s = s.strip_prefix("```json").or_else(|| s.strip_prefix("```")).unwrap_or(s);
    s.strip_suffix("```").unwrap_or(s).trim().to_string()
}

fn parse_json(raw: &str) -> Result<Value> {
    serde_json::from_str(&clean_answer(raw)).map_err(|e| AiError::BadAnswer(e.to_string()))
}

fn json_opts() -> ChatOptions {
    ChatOptions { json: true, ..ChatOptions::default() }
}

/// Translate `lines` into `target` (a language name or BCP-47 tag). The result has exactly one
/// entry per input line, in order; a line the model could not translate is retried alone, and an
/// error is returned if it still fails.
pub fn translate_lines(llm: &dyn Llm, lines: &[String], target: &str, source: Option<&str>) -> Result<Vec<String>> {
    let mut out = Vec::with_capacity(lines.len());
    for chunk in lines.chunks(BATCH) {
        match translate_batch(llm, chunk, target, source) {
            Ok(v) => out.extend(v),
            Err(_) if chunk.len() > 1 => {
                for l in chunk {
                    out.extend(translate_batch(llm, std::slice::from_ref(l), target, source)?);
                }
            }
            Err(e) => return Err(e),
        }
    }
    Ok(out)
}

fn translate_batch(llm: &dyn Llm, lines: &[String], target: &str, source: Option<&str>) -> Result<Vec<String>> {
    let from = source.map(|s| format!(" from {s}")).unwrap_or_default();
    let system = format!(
        "You translate video captions{from} into {target}. Keep each caption short enough to read on screen, \
         keep names and numbers, keep line breaks (\\n) where they are, and add nothing. \
         Answer with JSON only: {{\"lines\":[...]}} with exactly {n} strings, in the same order as the input.",
        n = lines.len()
    );
    let user = Value::from(lines.iter().map(|l| Value::from(l.as_str())).collect::<Vec<_>>()).to_string();
    let answer = llm.chat(&[Message::system(system), Message::user(user)], &json_opts())?;
    let v = parse_json(&answer)?;
    let arr = v.get("lines").and_then(Value::as_array).or_else(|| v.as_array()).ok_or_else(|| AiError::BadAnswer("no `lines` array".into()))?;
    let got: Vec<String> = arr.iter().filter_map(|x| x.as_str().map(str::to_string)).collect();
    if got.len() != lines.len() {
        return Err(AiError::BadAnswer(format!("expected {} lines, got {}", lines.len(), got.len())));
    }
    Ok(got)
}

#[derive(Debug, Clone, PartialEq)]
pub struct Summary {
    pub summary: String,
    pub topics: Vec<String>,
}

/// Summarise a transcript in two or three sentences and list its main topics.
pub fn summarize(llm: &dyn Llm, transcript: &str) -> Result<Summary> {
    let text: String = transcript.chars().take(MAX_TRANSCRIPT_CHARS).collect();
    let system = "You summarise spoken video transcripts. Use only what the transcript says. \
                  Answer with JSON only: {\"summary\":\"two or three sentences\",\"topics\":[\"short topic\", ...]} with at most 8 topics.";
    let answer = llm.chat(&[Message::system(system), Message::user(text)], &json_opts())?;
    let v = parse_json(&answer)?;
    let summary = v.get("summary").and_then(Value::as_str).ok_or_else(|| AiError::BadAnswer("no `summary`".into()))?.trim().to_string();
    let topics = v.get("topics").and_then(Value::as_array).map(|a| a.iter().filter_map(|t| t.as_str().map(str::to_string)).collect()).unwrap_or_default();
    Ok(Summary { summary, topics })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Answers from a script, one per call.
    struct Script(Mutex<Vec<String>>);
    impl Llm for Script {
        fn model(&self) -> &str {
            "fake"
        }
        fn chat(&self, _: &[Message], _: &ChatOptions) -> Result<String> {
            let mut q = self.0.lock().unwrap();
            if q.is_empty() { Err(AiError::Server("script ran out".into())) } else { Ok(q.remove(0)) }
        }
    }
    fn script(a: &[&str]) -> Script {
        Script(Mutex::new(a.iter().map(|s| s.to_string()).collect()))
    }

    #[test]
    fn clean_answer_strips_reasoning_and_fences() {
        assert_eq!(clean_answer("<think>hmm</think>\n```json\n{\"a\":1}\n```"), "{\"a\":1}");
    }

    #[test]
    fn translates_in_order() {
        let llm = script(&["<think>x</think>{\"lines\":[\"Bonjour\",\"Au revoir\"]}"]);
        let got = translate_lines(&llm, &["Hello".into(), "Goodbye".into()], "French", None).unwrap();
        assert_eq!(got, ["Bonjour", "Au revoir"]);
    }

    #[test]
    fn wrong_line_count_retries_line_by_line() {
        let llm = script(&["{\"lines\":[\"Bonjour\"]}", "{\"lines\":[\"Bonjour\"]}", "{\"lines\":[\"Salut\"]}"]);
        let got = translate_lines(&llm, &["Hello".into(), "Hi".into()], "French", None).unwrap();
        assert_eq!(got, ["Bonjour", "Salut"]);
    }

    #[test]
    fn unusable_answer_is_an_error_not_a_guess() {
        let llm = script(&["not json", "still not json"]);
        assert!(matches!(translate_lines(&llm, &["Hi".into()], "French", None), Err(AiError::BadAnswer(_))));
    }

    #[test]
    fn summary_parses() {
        let llm = script(&["{\"summary\":\"A talk.\",\"topics\":[\"editing\",\"color\"]}"]);
        let s = summarize(&llm, "words").unwrap();
        assert_eq!((s.summary.as_str(), s.topics.len()), ("A talk.", 2));
    }
}
