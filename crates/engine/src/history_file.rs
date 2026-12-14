//! The undo history written beside the project, so reopening it gives the steps back.
//!
//! The History panel is only useful if the session that made the steps still runs; a project
//! reopened the next morning started empty. Each step already carries the whole project it undoes,
//! so the file is the steps themselves: the label, the command that made them and the document.
//! It sits next to the project (`<project>.history.json`) rather than in the data folder, so the
//! history travels with the file it belongs to.

use std::sync::Arc;

use filmcraft_project::Project;
use serde_json::{Value, json};

use crate::Session;

/// The suffix of the sidecar that holds the history.
pub const SIDECAR_SUFFIX: &str = ".history.json";

/// Where the history of `path` lives.
pub fn sidecar(path: &str) -> String {
    format!("{path}{SIDECAR_SUFFIX}")
}

fn steps(history: &[(String, Arc<Project>, Option<String>)]) -> Vec<Value> {
    history
        .iter()
        .map(|(label, project, command)| {
            json!({
                "label": label,
                "command": command,
                // The document as the project file stores it: text, so the sidecar stays readable.
                "project": String::from_utf8_lossy(&filmcraft_format::encode(project, true)),
            })
        })
        .collect()
}

/// Writes the session's undo and redo steps beside `path`. A project with no steps clears the
/// sidecar, so a cleared history does not come back after a restart.
pub fn save(s: &Session, path: &str) -> Result<(), String> {
    let side = sidecar(path);
    let body = json!({
        "version": 1,
        "undo": steps(&s.history.undo),
        "redo": steps(&s.history.redo),
    });
    let bytes = serde_json::to_vec(&body).map_err(|e| format!("{side}: {e}"))?;
    s.services.write_file(&side, &bytes).map_err(|e| format!("{side}: {e}"))
}

fn read_steps(value: &Value, key: &str) -> Vec<(String, Arc<Project>, Option<String>)> {
    value
        .get(key)
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|step| {
                    let label = step.get("label").and_then(Value::as_str)?.to_string();
                    let text = step.get("project").and_then(Value::as_str)?;
                    let project = filmcraft_format::decode(text.as_bytes()).ok()?.project;
                    let command = step.get("command").and_then(Value::as_str).map(str::to_string);
                    Some((label, Arc::new(project), command))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Replaces the session's undo and redo steps with the ones beside `path`. A missing or unreadable
/// sidecar leaves the history empty, which is what a project with no saved steps should show.
pub fn load(s: &Session, path: &str) -> (Vec<(String, Arc<Project>, Option<String>)>, Vec<(String, Arc<Project>, Option<String>)>) {
    let side = sidecar(path);
    let Ok(bytes) = s.services.read_file(&side) else {
        return (Vec::new(), Vec::new());
    };
    let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
        return (Vec::new(), Vec::new());
    };
    let mut undo = read_steps(&value, "undo");
    let redo = read_steps(&value, "redo");
    // A sidecar from a longer session keeps the newest steps, as the session would.
    if undo.len() > s.history.limit {
        undo.drain(..undo.len() - s.history.limit);
    }
    (undo, redo)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_history_survives_a_save_and_a_reopen() {
        let mut s = crate::Session::default();
        s.execute("file.openDemoProject", json!({})).expect("the demo opens");
        s.history.limit = 100;
        s.history.undo.push(("Move 2 clips".into(), s.project.clone(), Some("timeline.move".into())));
        let dir = std::env::temp_dir().join(format!("fc-history-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("p.fcproj").to_string_lossy().to_string();
        save(&s, &path).expect("the sidecar writes");
        let (undo, redo) = load(&s, &path);
        assert_eq!(undo.len(), 1, "one step came back");
        assert_eq!(undo[0].0, "Move 2 clips");
        assert!(redo.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
