mod compact;
mod equation;
#[cfg(test)]
mod host_tests;
mod math;
mod math_preview;
mod mcp;
mod mermaid;
mod message_math;
mod panel;
mod pixels;
mod provider;
mod session;
mod snap;
mod transcript;

pub use provider::set_config_dir;
use provider::{Agent, ToolCall};
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};

/// The app owns its edit dispatcher, undo stack and current document. No filesystem or
/// desktop control is implicitly granted by implementing this interface.
pub trait Host {
    fn app_name(&self) -> &'static str;
    /// Include document identity, revision and selection so previously offered actions
    /// cannot silently land on a different target while awaiting a model or approval.
    fn target(&self) -> String;
    fn tools(&self) -> Vec<Tool>;
    fn call(&mut self, name: &str, args: &Value) -> Result<Value, String>;
    fn reference(&self, name: &str) -> Option<Value>;
    fn references(&self) -> &'static [&'static str];
    /// Provide a bounded render of the native editing surface, only after explicit consent.
    fn supports_visual(&self) -> bool {
        false
    }
    fn visual_png(&self) -> Result<Vec<u8>, String> {
        Err("This editor has no visual snapshot.".into())
    }
}

#[derive(Clone)]
pub struct Tool {
    name: String,
    description: String,
    parameters: Value,
    writes: bool,
    section: String,
}
impl Tool {
    pub fn new(name: &str, description: &str, parameters: Value, writes: bool) -> Self {
        Self { name: name.into(), description: description.into(), parameters, writes, section: if writes { "Edit" } else { "Inspect" }.into() }
    }
    pub fn section(mut self, name: &str) -> Self {
        self.section = name.into();
        self
    }
    fn schema(&self) -> Value {
        json!({"type":"function","function":{"name":self.name,"description":self.description,"parameters":self.parameters}})
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Mode {
    Chat,
    #[default]
    Read,
    Edit,
    Mcp,
}

impl Mode {
    fn writes(self) -> bool {
        matches!(self, Self::Edit | Self::Mcp)
    }
    fn initial(agent: Option<&Agent>) -> Self {
        match agent.and_then(|a| a.default_profile.as_deref()) {
            Some("write") => Self::Edit,
            Some("write_mcp") => Self::Mcp,
            Some("minimal") => Self::Chat,
            _ => Self::Read,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Chat => "Chat only",
            Self::Read => "Read only",
            Self::Edit => "Read / write",
            Self::Mcp => "Read / write / MCP",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ToolRounds(Option<usize>);

impl Default for ToolRounds {
    fn default() -> Self {
        Self(Some(12))
    }
}

impl ToolRounds {
    fn final_request(self, completed: usize) -> bool {
        self.0.is_some_and(|limit| completed >= limit.saturating_sub(1))
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Approval {
    #[default]
    Ask,
    AlwaysAllow,
}

impl Approval {
    fn label(self) -> &'static str {
        match self {
            Self::Ask => "Ask every time",
            Self::AlwaysAllow => "Always allow",
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
struct AgentKey(String, String, String, String, [u8; 32]);
impl From<&Agent> for AgentKey {
    fn from(a: &Agent) -> Self {
        Self(a.name.clone(), a.provider.clone(), a.model.clone(), a.endpoint.clone(), a.credential_identity)
    }
}

#[derive(Default)]
struct Thread {
    retained_tokens: std::cell::OnceCell<usize>,
    summary: String,
    history: VecDeque<Vec<Value>>,
    log: VecDeque<Line>,
    title: String,
    owner: Option<AgentKey>,
}
struct Line {
    speaker: &'static str,
    text: String,
    details: Option<String>,
}
impl Thread {
    fn line(&mut self, speaker: &'static str, text: impl Into<String>) {
        self.record(Line { speaker, text: text.into(), details: None });
    }
    fn tool(&mut self, speaker: &'static str, caption: impl Into<String>, details: String) {
        self.record(Line { speaker, text: caption.into(), details: Some(details) });
    }
    fn record(&mut self, line: Line) {
        self.log.push_back(line);
        while self.log.len() > 160
            || (self.log.len() > 1 && self.log.iter().map(|l| l.text.len() + l.details.as_ref().map_or(0, String::len)).sum::<usize>() > 512 * 1024)
        {
            self.log.pop_front();
        }
    }
    fn assistant(&mut self, thinking: &str, content: &str, finished: bool) {
        let (why, answer) = transcript::assistant_parts(thinking, content, finished);
        if !why.is_empty() {
            self.line("Thinking", why);
        }
        if !answer.is_empty() {
            self.line("Assistant", answer);
        }
    }
}
struct Turn {
    agent: Agent,
    target: String,
    section: String,
    approval: Approval,
    rounds: usize,
    native: BTreeMap<String, bool>,
    offered: mcp::Offered,
    wire: Vec<Value>,
    queue: VecDeque<ToolCall>,
    external: Option<mcp::Pending>,
    manual_compact: bool,
    maintenance: Option<compact::Work>,
    overflow_retry: bool,
    final_answer: bool,
    job: Option<provider::Job>,
    partial: String,
    thinking: String,
    estimated: usize,
    fixed: usize,
    snap_cache: std::sync::Arc<std::sync::Mutex<snap::Cache>>,
    visual: Option<(Value, usize)>,
}

#[derive(Default)]
pub struct Wingman {
    loaded: bool,
    mode: Mode,
    approval: Approval,
    tool_rounds: ToolRounds,
    agents: Vec<Agent>,
    selected: usize,
    discovery: Option<provider::Discovery>,
    mcp: mcp::Hub,
    thread: Thread,
    archives: VecDeque<Thread>,
    turn: Option<Turn>,
    draft: String,
    note: String,
    show_tools: bool,
    show_thinking: bool,
}

impl Wingman {
    /// Close transports and release one-turn permissions without undoing completed user edits.
    pub fn close(&mut self) {
        self.stop();
        self.approval = Approval::Ask;
        self.discovery = None;
        self.mcp.disconnect();
    }
    fn stop(&mut self) {
        if let Some(turn) = self.turn.take() {
            self.recover(turn, "Not applied: the turn was stopped.");
            self.thread.line("Wingman", "Stopped. Previously applied edits remain in the document.");
        }
    }
    fn recover(&mut self, turn: Turn, reason: &str) {
        let external = turn.external.map(|mut e| {
            let outcome = e.poll();
            interrupted_external(&e.id, outcome)
        });
        if let Some(wire) = interrupted_history(turn.wire, external, turn.queue, reason) {
            self.thread.remember(wire);
        }
        self.thread.assistant(&turn.thinking, &turn.partial, false);
    }
    fn fresh(&mut self) {
        self.close();
        if !self.thread.log.is_empty() {
            self.archives.push_front(std::mem::take(&mut self.thread));
            self.archives.truncate(8);
        }
        self.thread = Thread::default();
        self.draft.clear();
        self.note.clear();
    }
    fn catalog(&mut self, agents: Vec<Agent>) {
        let old = self.agents.get(self.selected).map(AgentKey::from);
        let i = old.as_ref().and_then(|k| agents.iter().position(|a| AgentKey::from(a) == *k)).unwrap_or(0);
        if old != agents.get(i).map(AgentKey::from) {
            self.fresh();
            self.mode = Mode::initial(agents.get(i));
        }
        self.agents = agents;
        self.selected = i;
    }
    fn reload(&mut self) {
        self.close();
        self.mcp.reload();
        self.loaded = true;
        match provider::load() {
            Ok(list) => {
                self.catalog(list);
                self.note.clear();
            }
            Err(e) => {
                self.catalog(vec![]);
                self.note = e;
            }
        }
    }
    fn change_mode(&mut self, mode: Mode) {
        if self.mode != mode {
            self.close();
            self.mode = mode;
        }
    }
}
// This is bookkeeping only. Never dispatch calls when closing the exchange: the next
// user message needs the original receipts, not another attempt to perform those edits.
fn interrupted_history(mut wire: Vec<Value>, external: Option<Value>, queue: VecDeque<ToolCall>, reason: &str) -> Option<Vec<Value>> {
    wire.extend(external);
    for call in queue {
        wire.push(json!({"role":"tool","tool_call_id":call.id,"content":reason}));
    }
    // No accepted provider response yet: don't replay the unfulfilled user request.
    (wire.len() > 1).then_some(wire)
}

fn uncertain_external(error: String) -> Value {
    json!({"outcome":"unknown","error":error,"message":"The call was already dispatched. Verify the external state before repeating it."})
}

fn interrupted_external(id: &str, outcome: Option<Result<Value, String>>) -> Value {
    let data = match outcome {
        Some(Ok(receipt)) => receipt,
        Some(Err(e)) => uncertain_external(e),
        None => json!({"outcome":"unknown","message":"External call dispatched; no receipt before interruption. Verify before repeating."}),
    };
    json!({"role":"tool","tool_call_id":id,"content":data.to_string()})
}
