//! `command.batch`: several commands as one all-or-nothing edit (#4152).
//!
//! The steps run in order inside [`Session::edit_group`], so the edits they make are one undo
//! step, named `label` (default [`DEFAULT_LABEL`]); no step folds into an undo step made before the
//! batch (a continued drag or typing). When a step fails, every step before it is rolled back: the
//! project, the editor state (selection, playhead, clipboard…), the undo and redo history, the
//! modified flag, the preferences and the Events log are as they were, and the error names the
//! failing step. The auto-save worker and playback get the project only as it is after the batch,
//! never a state from inside it. The batch is one call to [`Session::execute`], so no other
//! command runs between its steps: the MCP server holds the session lock once for it, and the
//! desktop app runs it as one control-channel request.
//!
//! A rollback can only put back what lives in the session. Every step is therefore checked before
//! the first one runs, and the batch is refused when a step is not an engine command (the app's
//! interface commands, `tool.*` and `window.*`, are not), when it changes the undo history, or when
//! [`refusal`] says it acts outside the project: files written, read or deleted, background jobs,
//! recording and live playback, the user's settings and libraries. A batch is also refused while a
//! multi-camera recording pass runs, or a mixer automation pass that can record (a strip or Clip
//! Mixer track in Latch, Touch or Write), since the pass keeps what steps set in its recorder and
//! writes it into the project when it stops. The pass every forward play starts records nothing
//! while every track is in Read, so a batch runs during plain playback; a step that makes it
//! record (switching a track to Touch, then moving its fader) fails the batch.

use serde_json::{Value, json};

use crate::commands::{CommandSpec, NamedKeys, always, bad};
use crate::{EngineError, Result, Session};

const CMD: &str = "command.batch";

/// The undo step's name when the caller gives no `label`.
pub const DEFAULT_LABEL: &str = "Batch";

/// Command families (id prefixes) that work outside the project: files and folders (`file.`
/// saves, opens, exports, imports; `media.` relinks, proxies, offline files), the export queue and
/// presets, the user's settings and libraries (preferences, shortcuts, effect presets, LUTs, label
/// colours), speech synthesis and voice-over recording, background jobs and the Events log.
const OUTSIDE_FAMILIES: &[&str] = &[
    "file.",
    "export.",
    "media.",
    "mediaBrowser.",
    "mediaCache.",
    "prefs.",
    "shortcuts.",
    "presets.",
    "lut.",
    "labels.",
    "tts.",
    "audio.voiceover.",
    "jobs.",
    "events.",
];

/// Commands of [`OUTSIDE_FAMILIES`] that only make or change project items.
const PROJECT_ONLY: &[&str] = &[
    "file.newSequence",
    "file.newSequenceFromClip",
    "file.newBin",
    "file.newBinFromSelection",
    "file.newSearchBin",
    "file.newOfflineFile",
    "file.newAdjustmentLayer",
    "file.newBarsAndTone",
    "file.newBlackVideo",
    "file.newColorMatte",
    "file.newCountingLeader",
    "file.newTransparentVideo",
    "presets.apply",
];

/// Commands of other families that write, read or delete files, start background jobs, download,
/// record or play back live, change a library kept outside the project, or open another program.
const OUTSIDE_COMMANDS: &[&str] = &[
    "captions.export",
    "captions.import",
    "captions.stylePreset.delete",
    "captions.stylePreset.save",
    "clip.extractAudio",
    "clip.sceneEditDetection",
    "clip.updateMetadata",
    "clipMixer.release",
    "clipMixer.touch",
    "edit.editOriginal",
    "edit.pasteMedia",
    "essentialSound.deletePreset",
    "essentialSound.savePreset",
    "graphics.newFromFile",
    "graphics.template.export",
    "graphics.template.install",
    "graphics.template.remove",
    "graphics.template.thumbnail",
    "lumetri.exportCube",
    "lumetri.presetThumbnails",
    "markers.exportCsv",
    "masks.track",
    "mixer.recordStart",
    "mixer.recordStop",
    "mixer.release",
    "mixer.touch",
    "multicam.recordStart",
    "multicam.recordStop",
    "project.ingestSettings",
    "sequence.deleteRenderFiles",
    "sequence.deleteRenderFilesInToOut",
    "sequence.renderAudio",
    "sequence.renderEffectsInToOut",
    "sequence.renderInToOut",
    "sequence.renderSelection",
    "sequence.transcribe",
    "transcript.downloadModel",
    "transcript.generate",
    "trim.cancelDynamic",
    "trim.playAround",
    "trim.shuttle",
    "trim.shuttleStop",
    "trim.tick",
];

/// Commands that stay inside the project unless their parameters name a file, which they then
/// read: (command, whether its parameters name a file).
const READS_A_FILE_WHEN: &[(&str, fn(&Value) -> bool)] =
    &[("lumetri.setInputLut", names_a_lut), ("lumetri.setLook", names_a_lut), ("graphics.template.apply", names_a_template_file)];

fn names_a_lut(p: &Value) -> bool {
    p.get("path").is_some_and(|v| !v.is_null())
}

/// A template's id, its name, or the path of a template file, under whichever key the command reads.
fn names_a_template_file(p: &Value) -> bool {
    crate::graphic_templates::template_key(p).is_some_and(crate::graphic_templates::names_a_file)
}

/// Commands that change the undo history itself.
const HISTORY: &[&str] = &["edit.undo", "edit.redo", "history.clear", "history.deleteRedoable"];

/// Why the command `id` called with `params` can't run inside a batch, or None when it can.
pub fn refusal(id: &str, params: &Value) -> Option<&'static str> {
    if id == CMD {
        return Some("batches can't be nested");
    }
    if HISTORY.contains(&id) {
        return Some("it changes the undo history");
    }
    let family = OUTSIDE_FAMILIES.iter().any(|f| id.starts_with(f)) && !PROJECT_ONLY.contains(&id);
    let reads_a_file = READS_A_FILE_WHEN.iter().any(|(cmd, names_a_file)| *cmd == id && names_a_file(params));
    if family || reads_a_file || OUTSIDE_COMMANDS.contains(&id) {
        return Some("it acts outside the project (files, background jobs, recording, settings or libraries), which a rollback can't take back");
    }
    None
}

/// One checked step: an engine command that may run in a batch, and its parameters (an object).
struct Step {
    id: String,
    params: Value,
}

/// Every step of `p`, checked before any of them runs.
fn steps(p: &Value) -> Result<Vec<Step>> {
    let list = p.get("steps").and_then(Value::as_array).ok_or_else(|| bad(CMD, "`steps` must be a list of {\"id\", \"params\"}"))?;
    let mut out = Vec::with_capacity(list.len());
    for (i, step) in list.iter().enumerate() {
        let n = i + 1;
        let fields = step.as_object().ok_or_else(|| bad(CMD, format!("step {n} must be an object {{\"id\", \"params\"}}")))?;
        if let Some(k) = fields.keys().find(|k| !matches!(k.as_str(), "id" | "params")) {
            return Err(bad(CMD, format!("step {n}: unknown key `{k}` (a step takes `id` and `params`); nothing ran")));
        }
        let id = fields.get("id").and_then(Value::as_str).ok_or_else(|| bad(CMD, format!("step {n} needs an `id` (a command id); nothing ran")))?;
        let params = match fields.get("params") {
            None | Some(Value::Null) => json!({}),
            Some(v @ Value::Object(_)) => v.clone(),
            Some(_) => return Err(bad(CMD, format!("step {n} ({id}): `params` must be an object; nothing ran"))),
        };
        if crate::commands::find(id).is_none() {
            return Err(bad(
                CMD,
                format!("step {n}: unknown command `{id}` (the app's interface commands, such as tool.* and window.*, can't run in a batch); nothing ran"),
            ));
        }
        if let Some(why) = refusal(id, &params) {
            return Err(bad(CMD, format!("step {n} ({id}) can't run in a batch: {why}; nothing ran")));
        }
        out.push(Step { id: id.to_string(), params });
    }
    Ok(out)
}

fn run(s: &mut Session, p: &Value) -> Result<Value> {
    let steps = steps(p)?;
    let label = match p.get("label") {
        None | Some(Value::Null) => DEFAULT_LABEL.to_string(),
        Some(Value::String(l)) if !l.trim().is_empty() => l.clone(),
        Some(_) => return Err(bad(CMD, "`label` must be a non-empty string")),
    };
    // a recording pass keeps what steps set (mixer moves, camera cuts) in its recorder, outside the
    // undo history, and writes it into the project when it stops: a rollback can't take that back.
    // The mixer pass that plain playback starts records nothing while every track is in Read.
    if s.mcrec.active() || crate::mixer::pass_can_record(s) {
        return Err(bad(
            CMD,
            "a multi-camera recording pass, or a mixer automation pass with a track in Latch, Touch or Write, is running, and a rollback can't take back what it records: stop playback or set the tracks to Read first; nothing ran",
        ));
    }
    // the mixer pass as it was (no gesture yet: checked above), to put back if the batch fails
    let mixrec = s.mixrec.clone();
    let total = steps.len();
    let (clean, prefs, events, journal) = (!s.is_dirty(), s.prefs.clone(), s.events.len(), s.journal.len());
    // the Events panel's log: a rolled-back step's messages describe a change that is gone
    let log = s.log.clone();
    // Copy Caption Track Style keeps its style in the session, not in the editor state
    let caption_style = s.caption_style_clipboard.clone();
    // the batch is a step of its own: its first edit must not fold into a drag or typing (Edit
    // Text's `merge`) made before it
    s.history.merge_key = None;
    // the steps' project states, which a failing step rolls back, go neither to the auto-save
    // worker nor to playback: a timer firing mid-batch must not auto-save one. The batch's own
    // `execute` sends them the outcome once the batch has succeeded or been rolled back.
    s.hold_snapshots = true;
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        s.edit_group(&label, |s| {
            let mut results = Vec::with_capacity(total);
            for (i, step) in steps.into_iter().enumerate() {
                let result = s.execute(&step.id, step.params).map_err(|e| {
                    EngineError::Other(format!("step {} of {total} ({}) failed: {e}; the batch was rolled back and nothing was applied", i + 1, step.id))
                })?;
                // a step made the running pass record (it set a track to Latch, Touch or Write
                // and moved one of its controls): that lives in the pass, not the undo step
                if !s.mixrec.gestures.is_empty() {
                    return Err(EngineError::Other(format!(
                        "step {} of {total} ({}) failed: it recorded automation into the running mixer pass, which a rollback can't take back; the batch was rolled back and nothing was applied",
                        i + 1,
                        step.id
                    )));
                }
                results.push(result);
            }
            Ok(results)
        })
    }));
    // a panic must not leave later commands' snapshots held: release, then let it go on
    s.hold_snapshots = false;
    let r = r.unwrap_or_else(|panic| std::panic::resume_unwind(panic));
    // `execute` journals the batch itself when it succeeds; the steps are part of that entry
    s.journal.truncate(journal);
    match r {
        Ok(results) => Ok(json!({"steps": results.len(), "results": results})),
        Err(mut e) => {
            // the events of the rolled-back steps (toasts, panels to reveal) describe changes that are gone
            s.events.truncate(events);
            s.log = log;
            s.caption_style_clipboard = caption_style;
            // what a step recorded into the mixer pass: playback stops hearing it, and the pass
            // writes nothing of it when it stops
            for g in &s.mixrec.gestures {
                s.previews.live.clear(g.strip, &g.lane);
            }
            s.mixrec = mixrec;
            // a step may have changed a preference as a side effect (Selection Follows Playhead)
            if s.prefs != prefs
                && let Err(why) = s.set_prefs(prefs)
            {
                e = EngineError::Other(format!("{e} (the preferences were put back but could not be saved: {why})"));
            }
            // a new revision for the restored project (frame caches refresh), modified only if it was before
            s.bump();
            if clean {
                s.saved_revision = s.revision;
            }
            Err(e)
        }
    }
}

pub(crate) fn commands() -> Vec<CommandSpec> {
    vec![CommandSpec {
        id: CMD,
        label: "Run Commands as One Step",
        menu: &[],
        shortcut: None,
        params: r#"{"steps":[{"id":str,"params":{}}],"label":str="Batch"} (all or nothing: one undo step; a failing step rolls back the whole batch; commands that act outside the project are refused before any step runs)"#,
        enabled: always,
        run,
        journal: true,
        named: NamedKeys::NONE,
    }]
}
