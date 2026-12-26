//! The Craft Link commands as rows of the command table.
//!
//! The `filmcraft-link` crate sits above the engine, so the rows only name what runs: the link
//! crate hands its runners to [`set_runners`] once at start-up. Until it does, a call fails with
//! "EffectCraft is not installed".

use std::sync::OnceLock;

use filmcraft_project::TrackKind;
use serde_json::Value;

use crate::commands::{CommandSpec, always, has_selection};
use crate::{EngineError, Result, Session};

/// What a Craft Link command runs.
pub type Runner = fn(&mut Session, &Value) -> Result<Value>;

/// The four runners of the link crate.
#[derive(Clone, Copy)]
pub struct Runners {
    pub edit_in: Runner,
    pub focus: Runner,
    pub unlink: Runner,
    pub refresh: Runner,
}

static RUNNERS: OnceLock<Runners> = OnceLock::new();

/// The link crate installs its runners here. The first call wins; a second call in one process is
/// the same set of functions.
pub fn set_runners(runners: Runners) -> bool {
    RUNNERS.set(runners).is_ok()
}

fn run(s: &mut Session, params: &Value, pick: fn(&Runners) -> Runner) -> Result<Value> {
    match RUNNERS.get() {
        Some(runners) => pick(runners)(s, params),
        None => Err(EngineError::Other("EffectCraft is not installed".into())),
    }
}

pub(crate) fn rows() -> Vec<CommandSpec> {
    vec![
        CommandSpec {
            id: "link.editIn",
            label: "Edit in EffectCraft",
            menu: &["Clip"],
            shortcut: Some("Cmd+Alt+Shift+E"),
            params: r#"{"instance":str?,"accept_unsupported":bool?}"#,
            enabled: edit_in_enabled,
            run: |s, p| run(s, p, |r| r.edit_in),
            journal: true,
            alt_shortcuts: &[],
        },
        CommandSpec {
            id: "link.focus",
            label: "Focus Link",
            menu: &[],
            shortcut: None,
            params: r#"{"link_id":str,"place":object?,"activation":object?}"#,
            enabled: always,
            run: |s, p| run(s, p, |r| r.focus),
            journal: false,
            alt_shortcuts: &[],
        },
        CommandSpec {
            id: "link.unlink",
            label: "Unlink from EffectCraft",
            menu: &["Clip"],
            shortcut: None,
            params: r#"{"link_id":str?}"#,
            enabled: has_selection,
            run: |s, p| run(s, p, |r| r.unlink),
            journal: true,
            alt_shortcuts: &[],
        },
        CommandSpec {
            id: "link.refresh",
            label: "Refresh Link",
            menu: &[],
            shortcut: None,
            params: r#"{"link_id":str,"epoch":int?}"#,
            enabled: always,
            run: |s, p| run(s, p, |r| r.refresh),
            journal: false,
            alt_shortcuts: &[],
        },
    ]
}

/// `link.editIn` is available when a video clip is selected and the selection is all linked to
/// one result or all unlinked. The strings are the ones `filmcraft_link::reopen` answers with.
/// An unsaved project is allowed: the UI asks where to save first, and the command itself
/// refuses to run without a path (the result movie goes next to the project file).
fn edit_in_enabled(s: &Session) -> std::result::Result<(), String> {
    let Some(sequence) = s.active_sequence() else {
        return Err("no sequence is open".into());
    };
    let mut video = false;
    let (mut link, mut plain) = (None::<String>, false);
    for clip in &s.state.selection {
        let Some((track_id, item)) = sequence.find_item(*clip) else { continue };
        if sequence.track(track_id).is_none_or(|track| track.kind != TrackKind::Video) {
            continue;
        }
        video = true;
        let Some(text) = s.project.item(item.item).and_then(|entry| entry.metadata.get("craft.link")) else {
            plain = true;
            continue;
        };
        let id = serde_json::from_str::<Value>(text).ok().and_then(|record| record.get("link_id").and_then(Value::as_str).map(str::to_string));
        let Some(id) = id else {
            return Err(format!("the link record on item {} is damaged", item.item.0));
        };
        match &link {
            Some(first) if *first != id => return Err("the selection holds clips of more than one link".into()),
            Some(_) => {}
            None => link = Some(id),
        }
    }
    if !video {
        return Err("select a video clip in the timeline".into());
    }
    if link.is_some() && plain { Err("the selection mixes linked and unlinked clips".into()) } else { Ok(()) }
}
