//! A batch preview runs inside one engine request on an isolated copy-on-write project.
//! An undo loop on the caller would lose redo history and leak selection, playhead and events.

use std::collections::BTreeMap;
use std::io;
use std::sync::Arc;

use filmcraft_project::{Caption, Marker, Project, TrackItem, Transition};
use serde_json::{Value, json};

use crate::{EngineError, Result, Services, Session};

/// Maximum batch size, also used when dispatching a preview in the live app.
pub const MAX_STEPS: usize = 128;
const MAX_ENTRIES: usize = 100_000;
const MAX_CHANGES: usize = 10_000;

fn invalid(reason: impl Into<String>) -> EngineError {
    crate::commands::bad("command.previewBatch", reason)
}

// Opt in only edits that work from project data. New commands, nested batches,
// external jobs and file operations must fail before the first step executes.
fn supported(id: &str) -> bool {
    matches!(
        id,
        "timeline.select"
            | "playhead.set"
            | "timeline.move"
            | "timeline.trim"
            | "timeline.razor"
            | "edit.clear"
            | "edit.rippleDelete"
            | "sequence.addEdit"
            | "sequence.addEditAllTracks"
            | "sequence.applyVideoTransition"
            | "sequence.applyAudioTransition"
            | "sequence.setTransition"
            | "sequence.removeTransition"
            | "markers.add"
            | "markers.edit"
            | "markers.delete"
    )
}

struct NoFiles;
impl Services for NoFiles {
    fn read_file(&self, _: &str) -> io::Result<Vec<u8>> {
        Err(io::ErrorKind::PermissionDenied.into())
    }
    fn write_file(&self, _: &str, _: &[u8]) -> io::Result<()> {
        Err(io::ErrorKind::PermissionDenied.into())
    }
}

pub(crate) fn preview(s: &mut Session, p: &Value) -> Result<Value> {
    let steps = p.get("steps").and_then(Value::as_array).ok_or_else(|| invalid("expected an array of steps"))?;
    if steps.len() > MAX_STEPS {
        return Err(invalid(format!("preview at most {MAX_STEPS} steps at once")));
    }
    let stop = match p.get("stopOnError") {
        None => true,
        Some(v) => v.as_bool().ok_or_else(|| invalid("stopOnError must be a boolean"))?,
    };
    for (index, step) in steps.iter().enumerate() {
        let id = step.get("id").and_then(Value::as_str).unwrap_or_default();
        if !supported(id) {
            return Err(invalid(format!("step {}: cannot preview command `{id}`", index + 1)));
        }
        if step.get("params").is_some_and(|v| !v.is_null() && !v.is_object()) {
            return Err(invalid(format!("step {}: expected a params object", index + 1)));
        }
    }
    let before = entries(&s.project)?;
    let mut work = Session::new(Arc::new(NoFiles));
    work.project = s.project.clone();
    work.state = s.state.clone();
    work.prefs = s.prefs.clone();
    // A placement must never start background speech recognition during a preview.
    work.prefs.media_analysis.auto_transcribe = false;
    work.history.limit = 1;
    let mut results = Vec::new();
    let mut failed = 0;
    for step in steps {
        let id = step["id"].as_str().ok_or_else(|| invalid("expected a command id"))?;
        let params = step.get("params").filter(|v| !v.is_null()).cloned().unwrap_or_else(|| json!({}));
        match work.execute(id, params) {
            Ok(v) => results.push(json!({"ok":true, "result":v})),
            Err(e) => {
                failed += 1;
                results.push(json!({"ok":false, "error":e.to_string()}));
                if stop {
                    break;
                }
            }
        }
    }
    let changes = changes(before, entries(&work.project)?)?;
    Ok(json!({"completed":results.len() - failed, "failed":failed, "results":results, "rolledBack":true, "changes":changes}))
}

// Key by owner and identity, never by track or position. A cross-track move
// is one changed clip. A clip marker and a sequence marker have different owners.
// Old duplicated sequences can share clip and marker IDs. A clip marker needs the
// containing sequence as well as its immediate owner to distinguish those copies.
type Key = (&'static str, u64, &'static str, u64, Option<u64>);

#[derive(PartialEq)]
enum Entry<'a> {
    Clip(u64, &'a TrackItem),
    Transition(u64, &'a Transition),
    Caption(u64, &'a Caption),
    Marker(&'a Marker),
}

impl Entry<'_> {
    fn span(&self) -> Value {
        match self {
            Self::Clip(track, c) => json!({"track":track, "start":c.start.0, "end":c.end().0, "sourceIn":c.source_in.0, "sourceOut":c.source_out().0}),
            Self::Transition(track, t) => json!({"track":track, "start":t.start.0, "end":t.end().0}),
            Self::Caption(track, c) => json!({"track":track, "start":c.start.0, "end":c.end().0}),
            Self::Marker(m) => json!({"start":m.start.0, "end":(m.start + m.duration).0}),
        }
    }
}

fn entries(project: &Project) -> Result<BTreeMap<Key, Entry<'_>>> {
    let mut out = BTreeMap::new();
    let mut add = |key, value| {
        if out.len() >= MAX_ENTRIES {
            return Err(invalid(format!("too many items to preview (limit {MAX_ENTRIES})")));
        }
        if out.insert(key, value).is_some() {
            return Err(invalid("duplicate identity in the project, cannot compare edits"));
        }
        Ok(())
    };
    for item in project.items.values() {
        if let Some(media) = item.as_media() {
            for m in &media.markers {
                add(("item", item.id.0, "marker", m.id.0, None), Entry::Marker(m))?;
            }
        }
        let Some(q) = item.as_sequence() else { continue };
        let seq = item.id.0;
        for m in &q.markers {
            add(("sequence", seq, "marker", m.id.0, None), Entry::Marker(m))?;
        }
        for t in q.all_tracks() {
            for c in &t.items {
                add(("sequence", seq, "clip", c.id.0, None), Entry::Clip(t.id.0, c))?;
                for m in &c.markers {
                    add(("ownerClip", c.id.0, "marker", m.id.0, Some(seq)), Entry::Marker(m))?;
                }
            }
            for tr in &t.transitions {
                add(("sequence", seq, "transition", tr.id.0, None), Entry::Transition(t.id.0, tr))?;
            }
        }
        for t in &q.caption_tracks {
            for c in &t.captions {
                add(("sequence", seq, "caption", c.id.0, None), Entry::Caption(t.id.0, c))?;
            }
        }
    }
    Ok(out)
}

fn changes(before: BTreeMap<Key, Entry<'_>>, mut after: BTreeMap<Key, Entry<'_>>) -> Result<Vec<Value>> {
    let mut rows = Vec::new();
    let mut push = |(owner, parent, kind, id, sequence): Key, change: &str, old: Option<&Entry<'_>>, new: Option<&Entry<'_>>| {
        if rows.len() >= MAX_CHANGES {
            return Err(invalid(format!("preview exceeds {MAX_CHANGES} changes, try fewer edits")));
        }
        let mut row = json!({(owner):parent, (kind):id, "change":change, "before":old.map(Entry::span), "after":new.map(Entry::span)});
        if let Some(seq) = sequence {
            row["sequence"] = json!(seq);
        }
        rows.push(row);
        Ok(())
    };
    for (key, old) in before {
        match after.remove(&key) {
            None => push(key, "removed", Some(&old), None)?,
            Some(new) if new != old => push(key, "changed", Some(&old), Some(&new))?,
            _ => {}
        }
    }
    for (key, new) in after {
        push(key, "added", None, Some(&new))?;
    }
    Ok(rows)
}
