//! Value gestures as undo steps: one gesture is one undo step, however many updates it sends.

use craft_behavior::EditEvent;
use serde::Serialize;
use serde_json::Value;

use crate::FilmcraftApp;

/// Runs one edit event of a value gesture through `command`. Begin records `session.undo_mark()`
/// and runs the command with `begin: true, merge: merge_key`; Update runs it with
/// `merge: merge_key`; Commit forgets the mark; Cancel (Escape) reverts to the mark with no undo
/// step.
#[allow(dead_code)] // P3(shell-w8): sh.A6
pub(crate) fn run<V: Serialize>(app: &mut FilmcraftApp, event: &EditEvent<V>, command: &str, params: Value, merge_key: &str) -> Result<Value, String> {
    let _ = (app, event, command, params, merge_key);
    todo!("sh.A6")
}

/// Records the undo mark of a gesture without running a command: Begin records the mark under
/// the gesture id, Commit forgets it, Cancel reverts to it. `run` is built on it.
#[allow(dead_code)] // P3(shell-w8): au.A34
pub(crate) fn track<V>(app: &mut FilmcraftApp, event: &EditEvent<V>) {
    let _ = (app, event);
    todo!("au.A34")
}
