//! Custom actions: small data files that name lists of existing commands to run on the selected
//! clips.
//!
//! One action file is `<data folder>/Custom Actions/<any folder>/action.json` ([`file::ActionFile`]).
//! It is data only: each of its actions is a list of steps, and each step one command of
//! [`file::ALLOWED_COMMANDS`]. One run (`customActions.run`) is one undo step; when a step fails,
//! what the run did is taken back and the error says which step failed and why.
//! See `docs/custom-actions.md`.

pub mod file;
mod store;

use std::path::{Path, PathBuf};

use filmcraft_project::{ClipId, Project, Sequence, TrackKind};
use serde_json::{Map, Value, json};

use crate::commands::{self, CommandSpec, NamedKeys, always, bad, str_p};
use crate::{EngineError, Result, Session};
use file::{Action, ActionFile, Edge, Step, Target};
pub use store::{FILE_NAME, FOLDER, MAX_FOLDERS};

struct Entry {
    folder: String,
    file: std::result::Result<ActionFile, String>,
}

/// The action files of the data folder.
#[derive(Default)]
pub struct CustomActions {
    dir: Option<PathBuf>,
    entries: Vec<Entry>,
    truncated: bool,
    /// Why the `Custom Actions` folder was not read, or not in full.
    folder_error: Option<String>,
}

impl CustomActions {
    /// Use `data_dir` and read its action files. Nothing is written.
    pub fn set_dir(&mut self, data_dir: &Path) {
        self.dir = Some(data_dir.to_path_buf());
        self.reload();
    }

    /// The `Custom Actions` folder, when a data folder is in use.
    pub fn folder(&self) -> Option<PathBuf> {
        self.dir.as_ref().map(|d| d.join(FOLDER))
    }

    /// Read the folder again.
    pub fn reload(&mut self) {
        let Some(root) = self.folder() else {
            return;
        };
        let store::Scan { found, truncated, error } = store::scan(&root);
        let mut entries: Vec<Entry> = Vec::with_capacity(found.len());
        for f in found {
            // the first folder in name order keeps an id
            let file = f.file.and_then(|a| {
                let taken = entries.iter().find(|e| e.file.as_ref().is_ok_and(|other| other.id == a.id || other.names_part(&a.id) || a.names_part(&other.id)));
                match taken {
                    Some(first) => Err(format!("the id `{}` clashes with the id of the action file in the folder `{}`: choose another", a.id, first.folder)),
                    None => Ok(a),
                }
            });
            entries.push(Entry { folder: f.folder, file });
        }
        self.entries = entries;
        self.truncated = truncated;
        self.folder_error = error;
    }

    fn find(&self, id: &str) -> Option<&ActionFile> {
        self.entries.iter().filter_map(|e| e.file.as_ref().ok()).find(|a| a.id == id)
    }

    /// Every folder, loaded or with the reason it was not.
    fn list(&self) -> Value {
        let files: Vec<Value> = self
            .entries
            .iter()
            .map(|e| match &e.file {
                Ok(a) => json!({
                    "folder": e.folder, "id": a.id, "name": a.name, "version": a.version, "description": a.description, "author": a.author, "error": null,
                    "actions": a.actions.iter().map(|x| json!({"id": x.id, "label": x.label, "steps": x.steps.len()})).collect::<Vec<_>>(),
                }),
                Err(why) => json!({"folder": e.folder, "id": null, "name": e.folder, "error": why, "actions": []}),
            })
            .collect();
        json!({
            "folder": self.folder().map(|f| f.to_string_lossy().into_owned()), "folderError": self.folder_error,
            "files": files, "truncated": self.truncated, "limit": MAX_FOLDERS,
        })
    }
}

fn list(s: &mut Session, _: &Value) -> Result<Value> {
    Ok(s.custom_actions.list())
}

fn reload(s: &mut Session, _: &Value) -> Result<Value> {
    s.custom_actions.reload();
    Ok(s.custom_actions.list())
}

fn run(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "customActions.run";
    let id = str_p(p, "file").ok_or_else(|| bad(CMD, "need `file` (the id of an action file)"))?;
    let found = s.custom_actions.find(id).cloned().ok_or_else(|| bad(CMD, format!("there is no working action file with the id `{}`", file::short(id))))?;
    let name = &found.name;
    let action = match (str_p(p, "action"), found.actions.as_slice()) {
        (Some(id), all) => all.iter().find(|a| a.id == id).ok_or_else(|| bad(CMD, format!("{name} has no action `{}`", file::short(id))))?,
        (None, [only]) => only,
        (None, []) => return Err(EngineError::Other(format!("{name} has nothing to run."))),
        (None, _) => return Err(bad(CMD, format!("{name} has several actions: say which with `action`"))),
    };
    let label = if action.label.is_empty() { name.as_str() } else { action.label.as_str() };
    let selection = s.state.selection.clone();
    // the run is one entry of the command journal, not its steps
    let journal = std::mem::take(&mut s.journal);
    // a step may ask to join the undo step before it (`merge`): the run never joins the user's last edit
    s.history.merge_key = None;
    s.uncommitted = Some(Vec::new());
    // held over the run, so that whatever changes this project later has to copy it
    let saved = (!s.is_dirty()).then(|| s.project.clone());
    let done = s.one_undo_step_or_none(label, |s| {
        // a panic here must not leave the run half done, nor auto-save and playback waiting for its end
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_steps(s, name, action, &selection)))
            .unwrap_or_else(|_| Err(EngineError::Other(format!("{name}: internal error (see the crash log). Nothing was changed."))))
    });
    let held = s.uncommitted.take().unwrap_or_default();
    // nor does the user's next edit join the run
    s.history.merge_key = None;
    s.journal = journal;
    if done.is_err() {
        s.state.selection = selection;
        // taking the steps back counts as a revision, but auto-save was told of none of them: the very project
        // that was saved is still saved
        if saved.is_some_and(|project| std::sync::Arc::ptr_eq(&project, &s.project)) {
            s.saved_revision = s.revision;
        }
    }
    let done = done?;
    for job in held {
        crate::stabilizer::cancel_job(s, job);
    }
    Ok(json!({"file": found.id, "action": action.id, "commands": done.commands, "clips": done.clips.len()}))
}

#[derive(Default)]
struct Done {
    commands: usize,
    clips: Vec<ClipId>,
}

fn run_steps(s: &mut Session, name: &str, action: &Action, selection: &[ClipId]) -> Result<Done> {
    let mut done = Done::default();
    // the selection the run began with, with the new piece in place of a clip a step cut
    let mut working = selection.to_vec();
    for (n, step) in action.steps.iter().enumerate() {
        // worked out now, so a step sees what the steps before it did
        for call in calls(s, step, &working, &mut done.clips) {
            let before = s.project.clone();
            s.execute(step.command, call).map_err(|e| {
                let label = commands::find(step.command).map_or(step.command, |c| c.label);
                let why = e.to_string();
                let why = file::shown(why.trim_end_matches('.'), 300);
                EngineError::Other(format!("{name}: step {} ({label}) failed: {why}. Nothing was changed.", n + 1))
            })?;
            done.commands += 1;
            follow_cuts(s, &before, &mut working);
            // a command may select what it made: the next step sees the same clips
            s.state.selection = working.clone();
        }
    }
    if done.commands > 0 {
        // the next run starts from the same clips as this one
        s.state.selection = selection.to_vec();
        return Ok(done);
    }
    Err(EngineError::Other(if action.steps.is_empty() {
        format!("{name} has nothing to run.")
    } else if selection.is_empty() {
        format!("{name}: select one or more clips in the timeline first.")
    } else {
        format!("{name}: nothing to do on the selected clips.")
    }))
}

/// A command that cuts a clip and selects the new piece (a frame hold) hands that piece, not the
/// part before it, to the steps after it.
fn follow_cuts(s: &Session, before: &Project, working: &mut [ClipId]) {
    // the selection was `working` when the command began: an equal one holds no new piece, and looking each clip up
    // after every command takes long with thousands of them
    if s.state.selection[..] == working[..] {
        return;
    }
    let (Some(q), Some(old)) = (s.active_sequence(), s.state.active_sequence.and_then(|id| before.sequence(id))) else {
        return;
    };
    for &new in s.state.selection.iter().filter(|c| old.find_item(**c).is_none()) {
        let Some((track, start)) = q.all_tracks().find_map(|t| t.item(new).map(|i| (t, i.start))) else {
            continue;
        };
        if let Some(cut) = working.iter_mut().find(|c| track.item(**c).is_some_and(|i| i.end() == start)) {
            *cut = new;
        }
    }
}

/// The parameter sets one step is run with: the step's own without a target, else one for all its
/// clips or one per clip, as the command takes them.
fn calls(s: &Session, step: &Step, selection: &[ClipId], touched: &mut Vec<ClipId>) -> Vec<Value> {
    let Some(target) = step.target else {
        return vec![Value::Object(step.params.clone())];
    };
    let clips: Vec<ClipId> = s.active_sequence().map(|q| selection.iter().copied().filter(|c| fits(q, *c, target, step.only)).collect()).unwrap_or_default();
    if clips.is_empty() {
        return Vec::new();
    }
    for c in &clips {
        if !touched.contains(c) {
            touched.push(*c);
        }
    }
    let with = |key: &str, value: Value| {
        let mut call: Map<String, Value> = step.params.clone();
        call.insert(key.to_string(), value);
        Value::Object(call)
    };
    // one call with the list where the command takes one; else one call per clip: naming the clips
    // keeps the command away from the playhead and the selection
    if commands::find(step.command).is_some_and(|c| c.named.contains(NamedKeys::CLIPS)) {
        vec![with("clips", json!(clips.iter().map(|c| c.0).collect::<Vec<_>>()))]
    } else {
        clips.iter().map(|c| with("clip", json!(c.0))).collect()
    }
}

/// Whether the selected clip is of the target's kind and its edge is as `only` says. An edge is
/// free when no clip on its track begins or ends exactly there.
fn fits(q: &Sequence, clip: ClipId, target: Target, only: Option<Edge>) -> bool {
    let Some(track) = q.all_tracks().find(|t| t.item(clip).is_some()) else {
        return false;
    };
    let kind_fits = match target {
        Target::Clips => true,
        Target::VideoClips => track.kind == TrackKind::Video,
        Target::AudioClips => track.kind == TrackKind::Audio,
    };
    let Some(it) = track.item(clip).filter(|_| kind_fits) else {
        return false;
    };
    let touches_start = || track.items.iter().any(|o| o.id != clip && o.end() == it.start);
    let touches_end = || track.items.iter().any(|o| o.id != clip && o.start == it.end());
    match only {
        None => true,
        Some(Edge::FreeStart) => !touches_start(),
        Some(Edge::FreeEnd) => !touches_end(),
        Some(Edge::TouchingStart) => touches_start(),
        Some(Edge::TouchingEnd) => touches_end(),
    }
}

fn spec(id: &'static str, label: &'static str, params: &'static str, run: fn(&mut Session, &Value) -> Result<Value>, journal: bool) -> CommandSpec {
    CommandSpec { id, label, menu: &[], shortcut: None, params, enabled: always, run, journal, named: NamedKeys::NONE }
}

pub(crate) fn commands() -> Vec<CommandSpec> {
    vec![
        spec("customActions.list", "List Custom Actions", "{}", list, false),
        spec("customActions.reload", "Reload Custom Actions", "{}", reload, false),
        spec("customActions.run", "Run Custom Action", r#"{"file":str,"action":str?}"#, run, true),
    ]
}
