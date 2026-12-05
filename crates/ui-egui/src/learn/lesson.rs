//! The lesson file format (spec §7.1) and its loader.

use serde::Deserialize;
use serde_json::Value;

/// Which course a lesson belongs to; `Basic` lessons come first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Session {
    Basic,
    Everything,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lesson {
    pub id: String,
    pub session: Session,
    pub title: String,
    pub order: u32,
    /// Workspace to switch to when the lesson starts.
    #[serde(default)]
    pub workspace: Option<String>,
    /// Demo-project checkpoint to load when the lesson starts.
    #[serde(default)]
    pub checkpoint: Option<String>,
    /// Inventory ids (`panel:`, `tool:`, `cmd:`, `ui:`) the lesson teaches beyond its targets and
    /// completions (`learn::coverage`).
    #[serde(default)]
    pub covers: Vec<String>,
    #[serde(rename = "step", default)]
    pub steps: Vec<Step>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    /// Automation id to point at; `None` shows a centred card.
    #[serde(default)]
    pub target: Option<String>,
    /// Something to show before the step (a panel or a workspace).
    #[serde(default)]
    pub reveal: Option<Reveal>,
    pub text: String,
    /// Replaces `text` when the built-in voice cannot speak on this platform, so the demo
    /// narration is quiet (`learn_demo::speech_available`).
    #[serde(default)]
    pub no_speech_text: Option<String>,
    /// Shown after the user has been idle on the step for a while.
    #[serde(default)]
    pub hint: Option<String>,
    /// Rendered as a key cap.
    #[serde(default)]
    pub shortcut: Option<String>,
    pub done: Done,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Reveal {
    Panel(String),
    Workspace(String),
}

/// When a step is complete.
#[derive(Clone, Debug, PartialEq)]
pub enum Done {
    /// The user pressed Next.
    Next,
    /// A command ran; `params`, when given, must be a subset of the command's parameters.
    Command {
        id: String,
        params: Option<Value>,
    },
    Tool(String),
    Workspace(String),
    PanelVisible(String),
    SelectionNonEmpty,
    /// The Program playhead is at a time in `[from, to]` (seconds, inclusive).
    PlayheadInRange {
        from: f64,
        to: f64,
    },
    /// Any one of these.
    Any(Vec<Done>),
}

/// The TOML spelling of [`Done`]: a word (`"next"`) or a one-kind table (`{ tool = "razor" }`).
/// Read through a generic value first so a table keeps serde's own diagnostics (an unknown field
/// is named), which an untagged enum would swallow.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DoneTable {
    command: Option<String>,
    params: Option<Value>,
    tool: Option<String>,
    workspace: Option<String>,
    panel_visible: Option<String>,
    selection_non_empty: Option<bool>,
    /// `[from, to]` in seconds, inclusive.
    playhead_in_range: Option<[f64; 2]>,
    any: Option<Vec<Value>>,
}

impl TryFrom<Value> for Done {
    type Error = String;

    fn try_from(repr: Value) -> Result<Self, String> {
        match repr {
            Value::String(w) => match w.as_str() {
                "next" => Ok(Done::Next),
                "selection_non_empty" => Ok(Done::SelectionNonEmpty),
                _ => Err(format!("unknown completion `{w}`")),
            },
            Value::Object(_) => {
                let t: DoneTable = serde_json::from_value(repr).map_err(|e| e.to_string())?;
                if t.params.is_some() && t.command.is_none() {
                    return Err("`params` needs `command`".into());
                }
                let mut kinds = Vec::new();
                if let Some(id) = t.command {
                    kinds.push(Done::Command { id, params: t.params });
                }
                if let Some(v) = t.tool {
                    kinds.push(Done::Tool(v));
                }
                if let Some(v) = t.workspace {
                    kinds.push(Done::Workspace(v));
                }
                if let Some(v) = t.panel_visible {
                    kinds.push(Done::PanelVisible(v));
                }
                if t.selection_non_empty == Some(true) {
                    kinds.push(Done::SelectionNonEmpty);
                }
                if let Some([from, to]) = t.playhead_in_range {
                    if !(from.is_finite() && to.is_finite() && from <= to) {
                        return Err("`playhead_in_range` needs finite seconds `[from, to]` with from <= to".into());
                    }
                    kinds.push(Done::PlayheadInRange { from, to });
                }
                if let Some(any) = t.any {
                    if any.is_empty() {
                        return Err("`any` is empty".into());
                    }
                    kinds.push(Done::Any(any.into_iter().map(Done::try_from).collect::<Result<_, _>>()?));
                }
                match kinds.len() {
                    1 => Ok(kinds.remove(0)),
                    0 => Err("completion table names no kind".into()),
                    _ => Err("completion table names more than one kind; use `any`".into()),
                }
            }
            other => Err(format!("a completion is a word or a table, not `{other}`")),
        }
    }
}

impl<'de> Deserialize<'de> for Done {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Done::try_from(Value::deserialize(d)?).map_err(serde::de::Error::custom)
    }
}

impl Done {
    /// Every command id this completion waits for, including those nested in `any`.
    pub fn commands(&self) -> Vec<&str> {
        match self {
            Done::Command { id, .. } => vec![id.as_str()],
            Done::Any(v) => v.iter().flat_map(Done::commands).collect(),
            _ => Vec::new(),
        }
    }
}

/// `*` in a target matches any run of characters (dynamic ids such as `timeline.clip.V1.*`).
pub fn target_matches(pattern: &str, id: &str) -> bool {
    match pattern.split_once('*') {
        None => pattern == id,
        Some((head, rest)) => {
            id.strip_prefix(head).is_some_and(|tail| (0..=tail.len()).filter(|&i| tail.is_char_boundary(i)).any(|i| target_matches(rest, &tail[i..])))
        }
    }
}

impl Lesson {
    /// Every tool, panel and workspace name the lesson uses that the app does not know, each as
    /// "`<kind>` `<name>`" (checked against `Tool::from_name`, `PanelKind::from_name` and
    /// `dock::WORKSPACES`).
    pub fn unknown_names(&self) -> Vec<String> {
        fn done_names(done: &Done, out: &mut Vec<String>) {
            match done {
                Done::Tool(t) if crate::state::Tool::from_name(t).is_none() => out.push(format!("tool `{t}`")),
                Done::Workspace(w) if !known_workspace(w) => out.push(format!("workspace `{w}`")),
                Done::PanelVisible(p) if crate::dock::PanelKind::from_name(p).is_none() => out.push(format!("panel `{p}`")),
                Done::Any(v) => v.iter().for_each(|d| done_names(d, out)),
                _ => {}
            }
        }
        let mut out = Vec::new();
        if let Some(w) = self.workspace.as_deref().filter(|w| !known_workspace(w)) {
            out.push(format!("workspace `{w}`"));
        }
        for step in &self.steps {
            match &step.reveal {
                Some(Reveal::Panel(p)) if crate::dock::PanelKind::from_name(p).is_none() => out.push(format!("panel `{p}`")),
                Some(Reveal::Workspace(w)) if !known_workspace(w) => out.push(format!("workspace `{w}`")),
                _ => {}
            }
            done_names(&step.done, &mut out);
        }
        out
    }
}

fn known_workspace(name: &str) -> bool {
    crate::dock::WORKSPACES.contains(&name)
}

/// Parse one lesson file.
pub fn parse(name: &str, src: &str) -> Result<Lesson, String> {
    toml::from_str(src).map_err(|e| format!("{name}: {e}"))
}

/// Parse every bundled lesson, sorted by (session, order).
pub fn load_all() -> Result<Vec<Lesson>, String> {
    load(super::LESSONS)
}

/// Parse lesson files (name, TOML source), sorted by (session, order). Refuses names the app does
/// not know and two lessons in one place of the order.
pub fn load(files: &[(&str, &str)]) -> Result<Vec<Lesson>, String> {
    let mut lessons = files.iter().map(|(name, src)| parse(name, src)).collect::<Result<Vec<_>, _>>()?;
    lessons.sort_by_key(|l| (l.session, l.order));
    for l in &lessons {
        let unknown = l.unknown_names();
        if !unknown.is_empty() {
            return Err(format!("{}: unknown {}", l.id, unknown.join(", ")));
        }
    }
    if let Some(w) = lessons.windows(2).find(|w| (w[0].session, w[0].order) == (w[1].session, w[1].order)) {
        return Err(format!("{} and {} share session and order", w[0].id, w[1].id));
    }
    Ok(lessons)
}
