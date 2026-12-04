//! Local AI for FilmCraft: language models that run on this computer through Ollama.
//!
//! - [`Llm`]: the one trait every model backend implements. Hosts and tests install their own.
//! - [`ollama`] (feature `ollama`): a blocking client for a local Ollama server. It refuses any
//!   host that is not the loopback interface, so transcripts and captions never leave the machine.
//! - [`pick_model`]: chooses the model to use; Qwen models are preferred.
//! - [`tasks`]: caption translation and transcript summary, built on [`Llm`].

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable))]

#[cfg(feature = "ollama")]
pub mod ollama;
pub mod tasks;

/// Model families tried in order when the user has not named a model.
pub const PREFERRED_FAMILIES: &[&str] = &["qwen3", "qwen2.5", "qwen"];

/// The model `ollama pull` suggestion shown when nothing suitable is installed.
pub const SUGGESTED_MODEL: &str = "qwen3:8b";

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum AiError {
    #[error("local AI is not available in this build (built without the `ollama` feature)")]
    Unavailable,
    #[error("`{0}` is not a local address; only localhost, 127.0.0.1 and [::1] are allowed")]
    NotLoopback(String),
    #[error("cannot reach Ollama at {0}: {1}. Start it with `ollama serve`")]
    Unreachable(String, String),
    #[error("Ollama has no models installed. Install one with `ollama pull {SUGGESTED_MODEL}`")]
    NoModels,
    #[error("model `{0}` is not installed. Install it with `ollama pull {0}`")]
    ModelMissing(String),
    #[error("Ollama answered with an error: {0}")]
    Server(String),
    #[error("the model's answer could not be used: {0}")]
    BadAnswer(String),
}

pub type Result<T> = std::result::Result<T, AiError>;

#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    pub role: &'static str,
    pub content: String,
}

impl Message {
    pub fn system(content: impl Into<String>) -> Message {
        Message { role: "system", content: content.into() }
    }
    pub fn user(content: impl Into<String>) -> Message {
        Message { role: "user", content: content.into() }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChatOptions {
    /// Ask for a JSON answer (Ollama's `format: "json"`).
    pub json: bool,
    pub temperature: f32,
}

impl Default for ChatOptions {
    fn default() -> Self {
        ChatOptions { json: false, temperature: 0.2 }
    }
}

/// A chat model. `chat` blocks until the whole answer is ready.
pub trait Llm: Send + Sync {
    /// The model name answers come from (`qwen3:8b`).
    fn model(&self) -> &str;
    fn chat(&self, messages: &[Message], options: &ChatOptions) -> Result<String>;
}

#[derive(Debug, Clone, PartialEq)]
pub struct ModelInfo {
    pub name: String,
    pub size: u64,
}

/// The model to use: `wanted` if installed (a bare name like `qwen3` matches `qwen3:8b`), else the
/// first installed model of a [`PREFERRED_FAMILIES`] family, else the first installed model.
pub fn pick_model(wanted: Option<&str>, installed: &[ModelInfo]) -> Result<String> {
    if installed.is_empty() {
        return Err(AiError::NoModels);
    }
    if let Some(w) = wanted.filter(|w| !w.is_empty()) {
        let found = installed.iter().find(|m| m.name == w).or_else(|| installed.iter().find(|m| m.name.split(':').next() == Some(w)));
        return found.map(|m| m.name.clone()).ok_or_else(|| AiError::ModelMissing(w.to_string()));
    }
    for family in PREFERRED_FAMILIES {
        if let Some(m) = installed.iter().find(|m| m.name.starts_with(family)) {
            return Ok(m.name.clone());
        }
    }
    Ok(installed[0].name.clone())
}

/// Whether `host` (with or without scheme and port) is the loopback interface.
pub fn is_loopback(host: &str) -> bool {
    let h = host.trim().trim_start_matches("http://").split('/').next().unwrap_or("");
    // `localhost:x@evil.com` has login info before `@`; the request would go to evil.com
    if h.contains('@') || host.contains(['\\', '@']) {
        return false;
    }
    let name = match h.strip_prefix('[') {
        Some(rest) => rest.split(']').next().unwrap_or(""),
        None => h.split(':').next().unwrap_or(""),
    };
    matches!(name, "localhost" | "127.0.0.1" | "::1")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(n: &str) -> ModelInfo {
        ModelInfo { name: n.into(), size: 1 }
    }

    #[test]
    fn prefers_qwen_over_other_models() {
        let got = pick_model(None, &[m("gemma4:e2b"), m("qwen2.5:7b"), m("qwen3:8b")]).unwrap();
        assert_eq!(got, "qwen3:8b");
        assert_eq!(pick_model(None, &[m("gemma4:e2b")]).unwrap(), "gemma4:e2b");
    }

    #[test]
    fn named_model_must_be_installed() {
        let list = [m("qwen3:8b")];
        assert_eq!(pick_model(Some("qwen3"), &list).unwrap(), "qwen3:8b");
        assert_eq!(pick_model(Some("llama3"), &list), Err(AiError::ModelMissing("llama3".into())));
        assert_eq!(pick_model(None, &[]), Err(AiError::NoModels));
    }

    #[test]
    fn only_loopback_hosts_pass() {
        for ok in ["localhost:11434", "http://127.0.0.1:11434", "[::1]:11434", "http://localhost"] {
            assert!(is_loopback(ok), "{ok}");
        }
        for bad in [
            "example.com",
            "http://192.168.1.5:11434",
            "localhost.evil.com",
            "127.0.0.1.evil.com",
            "localhost:x@evil.com",
            "[::1]@evil.com",
            "http://127.0.0.1:1@evil.com",
        ] {
            assert!(!is_loopback(bad), "{bad}");
        }
    }
}
