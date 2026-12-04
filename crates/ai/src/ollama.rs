//! A blocking client for a local Ollama server (<https://github.com/ollama/ollama/blob/main/docs/api.md>).

use std::time::Duration;

use serde_json::{Value, json};

use crate::{AiError, ChatOptions, Llm, Message, ModelInfo, Result, is_loopback, pick_model};

pub const DEFAULT_HOST: &str = "127.0.0.1:11434";

/// Generating a long answer on a CPU is slow; this only stops a hung server.
const TIMEOUT: Duration = Duration::from_secs(300);

pub struct Ollama {
    base: String,
    model: String,
    agent: ureq::Agent,
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder().timeout_global(Some(TIMEOUT)).http_status_as_error(false).build().into()
}

fn base_url(host: &str) -> Result<String> {
    if !is_loopback(host) {
        return Err(AiError::NotLoopback(host.to_string()));
    }
    let h = host.trim().trim_start_matches("http://").trim_end_matches('/');
    Ok(format!("http://{h}"))
}

/// `host` from the caller, else the `OLLAMA_HOST` variable, else [`DEFAULT_HOST`].
pub fn resolve_host(host: Option<&str>) -> String {
    host.map(str::to_string).or_else(|| std::env::var("OLLAMA_HOST").ok()).filter(|h| !h.trim().is_empty()).unwrap_or_else(|| DEFAULT_HOST.to_string())
}

/// The models the server has installed.
pub fn list_models(host: &str) -> Result<Vec<ModelInfo>> {
    let base = base_url(host)?;
    let mut resp = agent().get(&format!("{base}/api/tags")).call().map_err(|e| AiError::Unreachable(base.clone(), e.to_string()))?;
    let v: Value = resp.body_mut().read_json().map_err(|e| AiError::Server(e.to_string()))?;
    Ok(v.get("models")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|m| Some(ModelInfo { name: m.get("name")?.as_str()?.to_string(), size: m.get("size").and_then(Value::as_u64).unwrap_or(0) }))
                .collect()
        })
        .unwrap_or_default())
}

impl Ollama {
    /// Connect to `host` and choose a model: `wanted` if given, else a Qwen model, else any.
    pub fn connect(host: Option<&str>, wanted: Option<&str>) -> Result<Ollama> {
        let host = resolve_host(host);
        let models = list_models(&host)?;
        let model = pick_model(wanted, &models)?;
        Ok(Ollama { base: base_url(&host)?, model, agent: agent() })
    }
}

impl Llm for Ollama {
    fn model(&self) -> &str {
        &self.model
    }

    fn chat(&self, messages: &[Message], options: &ChatOptions) -> Result<String> {
        let mut body = json!({
            "model": self.model,
            "stream": false,
            // Qwen3 thinks by default, which is slow and not wanted for translation.
            "think": false,
            "messages": messages.iter().map(|m| json!({"role": m.role, "content": m.content})).collect::<Vec<_>>(),
            "options": {"temperature": options.temperature},
        });
        if options.json {
            body["format"] = json!("json");
        }
        let url = format!("{}/api/chat", self.base);
        let mut resp = self.agent.post(&url).send_json(&body).map_err(|e| AiError::Unreachable(self.base.clone(), e.to_string()))?;
        let status = resp.status().as_u16();
        let v: Value = resp.body_mut().read_json().map_err(|e| AiError::Server(e.to_string()))?;
        if status != 200 {
            return Err(AiError::Server(v.get("error").and_then(Value::as_str).unwrap_or("unknown error").to_string()));
        }
        v.pointer("/message/content").and_then(Value::as_str).map(str::to_string).ok_or_else(|| AiError::BadAnswer("no message content".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    /// Serve `reply` once on a loopback port; returns the port.
    fn serve(reply: &'static str) -> u16 {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            if let Ok((mut s, _)) = l.accept() {
                let mut buf = [0u8; 8192];
                let _ = s.read(&mut buf);
                let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", reply.len(), reply);
            }
        });
        port
    }

    #[test]
    fn refuses_remote_hosts() {
        assert!(matches!(list_models("example.com:11434"), Err(AiError::NotLoopback(_))));
    }

    #[test]
    fn lists_models() {
        let port = serve(r#"{"models":[{"name":"qwen3:8b","size":5200000000}]}"#);
        let got = list_models(&format!("127.0.0.1:{port}")).unwrap();
        assert_eq!(got, [ModelInfo { name: "qwen3:8b".into(), size: 5_200_000_000 }]);
    }

    #[test]
    fn unreachable_server_says_how_to_start_it() {
        let e = list_models("127.0.0.1:1").unwrap_err();
        assert!(e.to_string().contains("ollama serve"), "{e}");
    }

    /// Needs a running Ollama with a model: `cargo test -p filmcraft-ai --features ollama -- --ignored`.
    #[test]
    #[ignore = "needs a local Ollama server"]
    fn live_translation() {
        let llm = Ollama::connect(None, None).unwrap();
        let got = crate::tasks::translate_lines(&llm, &["Good morning".to_string(), "See you tomorrow".to_string()], "French", Some("en")).unwrap();
        eprintln!("{} -> {got:?}", llm.model());
        assert_eq!(got.len(), 2);
    }
}
