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
    /// Any one of these.
    Any(Vec<Done>),
}

/// The TOML spelling of [`Done`]: a word (`"next"`) or a one-kind table (`{ tool = "razor" }`).
#[derive(Deserialize)]
#[serde(untagged)]
enum DoneRepr {
    Word(String),
    Table(DoneTable),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DoneTable {
    command: Option<String>,
    params: Option<Value>,
    tool: Option<String>,
    workspace: Option<String>,
    panel_visible: Option<String>,
    selection_non_empty: Option<bool>,
    any: Option<Vec<DoneRepr>>,
}

impl TryFrom<DoneRepr> for Done {
    type Error = String;

    fn try_from(repr: DoneRepr) -> Result<Self, String> {
        match repr {
            DoneRepr::Word(w) => match w.as_str() {
                "next" => Ok(Done::Next),
                "selection_non_empty" => Ok(Done::SelectionNonEmpty),
                _ => Err(format!("unknown completion `{w}`")),
            },
            DoneRepr::Table(t) => {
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
        }
    }
}

impl<'de> Deserialize<'de> for Done {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Done::try_from(DoneRepr::deserialize(d)?).map_err(serde::de::Error::custom)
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

/// Parse one lesson file.
pub fn parse(name: &str, src: &str) -> Result<Lesson, String> {
    toml::from_str(src).map_err(|e| format!("{name}: {e}"))
}

/// Parse every bundled lesson, sorted by (session, order).
pub fn load_all() -> Result<Vec<Lesson>, String> {
    let mut lessons = super::LESSONS.iter().map(|(name, src)| parse(name, src)).collect::<Result<Vec<_>, _>>()?;
    lessons.sort_by_key(|l| (l.session, l.order));
    Ok(lessons)
}
