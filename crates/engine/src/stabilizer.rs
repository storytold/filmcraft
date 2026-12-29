//! Warp Stabilizer analysis (`effects.stabilize`, `effects.stopStabilize`).
//!
//! Applying Warp Stabilizer does **not** analyse the clip: the effect renders unchanged until the
//! user presses its Stabilize button. That command sets the effect's `stabilize` flag and runs the
//! frame analysis in a background job (`jobs.list` shows it, `jobs.cancel` stops it). Rendering
//! then reads the cached camera path; it never starts an analysis on its own.
//!
//! Changing any other parameter of the effect clears `stabilize` and stops the running analysis
//! ([`cancel`]), so the button has to be pressed again — as in Premiere. `effects.stopStabilize`
//! stops the job and clears the flag in one step.
//!
//! The invariant behind all of it: an effect's `stabilize` flag is on only while an analysis runs
//! for it or while it holds an analysis the renderer can use. Whatever invalidates the analysis
//! clears the flag and the analysis together and stops a running job; a job that ends without
//! storing an analysis clears the flag it set ([`poll`]).

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use filmcraft_project::effect::StabilizerAnalysis;
use filmcraft_project::{ClipId, EffectInstance, ItemId, MediaRef, ParamValue, Sequence, TrackItem, TrackMethod};
use serde_json::{Value, json};

use crate::commands::{CommandSpec, bad, bool_p, clip_p, has_seq};
use crate::{EngineError, Result, Session};

/// A finished job result, kept separate from the job's published result until [`poll`] has
/// applied or discarded the analysis.
type JobResult = std::result::Result<filmcraft_export::Report, String>;

/// A running Warp Stabilizer analysis: which clip's effect it belongs to.
pub struct PendingStabilizer {
    pub job: u64,
    pub clip: ClipId,
    pub effect: usize,
    /// The sequence the clip lives in (the analysis uses that sequence's frame rate).
    pub seq: ItemId,
    /// `Session::document_epoch` when the job started: ids mean something else in another project.
    epoch: u64,
    /// The effect as it was when the press started, without the `stabilize` flag and analysis:
    /// lets the job follow that effect through stack edits instead of trusting an index.
    identity: EffectInstance,
    /// The edit already cleared the flag, so this job no longer owns an effect.
    invalidated: bool,
    /// Shared only by snapshots of the effect that started this job.
    press: Arc<()>,
    /// Cooperative cancellation for the analysis threads (the job's own flag as well, so
    /// `jobs.cancel` reaches both).
    stop: Arc<AtomicBool>,
    /// The finished analysis, attached by the worker and saved into the effect by [`poll`].
    analysis: Arc<Mutex<Option<StabilizerAnalysis>>>,
    /// What the worker produced, published as the job's result only once [`poll`] has decided.
    outcome: Arc<Mutex<Option<JobResult>>>,
    /// Set by [`poll`] when it publishes the terminal status: the worker checks it under the
    /// status lock before writing, so a late update cannot replace the published status.
    settled: Arc<AtomicBool>,
}

/// A worker's progress/status text, refused once [`poll`] has published the terminal status.
fn write_status(status: &Mutex<String>, settled: &AtomicBool, text: impl FnOnce() -> String) {
    let mut current = status.lock().unwrap_or_else(|e| e.into_inner());
    if !settled.load(Ordering::Relaxed) {
        *current = text();
    }
}

/// The identity used to follow an effect through stack edits: its settings, masks and switches
/// with the per-job `stabilize` flag and stored analysis removed.
fn effect_identity(e: &EffectInstance) -> EffectInstance {
    let mut c = e.clone();
    c.analysis = None;
    c.stabilizer_press = None;
    // The flag is what the job sets, not part of the effect's identity: a sparse instance has no
    // parameter before `set_flag` inserts it, and both must still match the same effect.
    c.params.remove("stabilize");
    c
}

pub(crate) fn commands() -> Vec<CommandSpec> {
    vec![
        CommandSpec {
            id: "effects.stabilize",
            label: "Stabilize",
            menu: &[],
            shortcut: None,
            params: r#"{"clip":id,"effect":index|id?="warp_stabilizer","wait":bool=false}"#,
            enabled: has_seq,
            run: stabilize,
            journal: true,
            named: crate::commands::NamedKeys::NONE,
        },
        CommandSpec {
            id: "effects.stopStabilize",
            label: "Stop Stabilizing",
            menu: &[],
            shortcut: None,
            params: r#"{"clip":id,"effect":index|id?="warp_stabilizer"}"#,
            enabled: has_seq,
            run: stop,
            journal: true,
            named: crate::commands::NamedKeys::NONE,
        },
    ]
}

/// The effect an `effect` parameter (index or id) names on the clip.
fn effect_index(s: &Session, clip: ClipId, p: &Value) -> Result<usize> {
    let seq = s.active_sequence().ok_or(EngineError::NoSequence)?;
    let (_, it) = seq.find_item(clip).ok_or_else(|| bad("effects.stabilize", "no such clip"))?;
    match p.get("effect") {
        None | Some(Value::Null) => it.effects.iter().position(|e| e.effect == "warp_stabilizer"),
        Some(Value::Number(n)) => n.as_u64().map(|n| n as usize).filter(|i| *i < it.effects.len()),
        Some(Value::String(id)) => it.effects.iter().position(|e| &e.effect == id),
        Some(_) => None,
    }
    .ok_or_else(|| bad("effects.stabilize", "no Warp Stabilizer effect on that clip"))
}

fn check(s: &Session, clip: ClipId, idx: usize) -> Result<TrackItem> {
    let seq = s.active_sequence().ok_or(EngineError::NoSequence)?;
    let (_, it) = seq.find_item(clip).ok_or_else(|| bad("effects.stabilize", "no such clip"))?;
    let e = it.effects.get(idx).ok_or_else(|| bad("effects.stabilize", "no such effect on that clip"))?;
    if e.effect != "warp_stabilizer" {
        return Err(bad("effects.stabilize", format!("effect {} is not Warp Stabilizer", e.effect)));
    }
    Ok(it.clone())
}

/// Whether `e` is a Warp Stabilizer with its `stabilize` flag on.
fn flag_on(e: &EffectInstance) -> bool {
    e.effect == "warp_stabilizer" && matches!(e.params.get("stabilize").map(|p| &p.value), Some(ParamValue::Bool(true)))
}

fn owns_press(effect: &EffectInstance, press: &Arc<()>) -> bool {
    effect.stabilizer_press.as_ref().is_some_and(|owner| Arc::ptr_eq(owner, press))
}

/// The press follows its original effect even if a different instance with identical settings moves into the old slot.
fn resolve(s: &Session, pj: &PendingStabilizer) -> Option<usize> {
    if pj.invalidated || pj.epoch != s.document_epoch {
        return None;
    }
    let (_, it) = s.project.sequence(pj.seq)?.find_item(pj.clip)?;
    it.effects.iter().position(|e| owns_press(e, &pj.press) && flag_on(e) && effect_identity(e) == pj.identity)
}

/// Snapshot the job's slot before a parameter edit clears its flag. Afterwards an identical
/// neighbour can look like the job's new home.
pub(crate) fn pending_slots(s: &Session, clips: &std::collections::HashSet<ClipId>) -> Vec<(ClipId, usize, u64)> {
    s.stabilizer_jobs
        .iter()
        .filter(|j| clips.contains(&j.clip) && Some(j.seq) == s.state.active_sequence)
        .filter_map(|j| resolve(s, j).map(|slot| (j.clip, slot, j.job)))
        .collect()
}

fn unfinished(s: &Session, pj: &PendingStabilizer) -> bool {
    s.jobs.iter().find(|j| j.id == pj.job).is_some_and(|j| !j.progress.finished.load(Ordering::Relaxed))
}

/// Whether an analysis is running for the clip's effect (the Stabilize button shows Stop).
pub fn running(s: &Session, clip: ClipId, effect: usize) -> bool {
    s.stabilizer_jobs.iter().any(|j| j.clip == clip && resolve(s, j) == Some(effect) && unfinished(s, j))
}

fn stop_pending(s: &Session, pj: &PendingStabilizer) {
    if let Some(j) = s.jobs.iter().find(|j| j.id == pj.job) {
        j.progress.cancel.store(true, Ordering::Relaxed);
    }
    pj.stop.store(true, Ordering::Relaxed);
}

/// Stop the analysis of the clip's effect (if any): the worker gives up at its next frame check.
/// A job whose effect already lost its flag (the caller cleared it first) is found by its last
/// known index.
pub fn cancel(s: &mut Session, clip: ClipId, effect: usize) {
    for pj in s.stabilizer_jobs.iter().filter(|j| j.clip == clip) {
        match resolve(s, pj) {
            Some(i) if i == effect => stop_pending(s, pj),
            None if pj.effect == effect => stop_pending(s, pj),
            _ => {}
        }
    }
}

/// Whether the effect at `idx` of `it` (a clip of `seq`) holds an analysis the renderer can use.
pub(crate) fn analysis_ready(seq: &Sequence, it: &TrackItem, idx: usize) -> bool {
    let Some(e) = it.effects.get(idx) else { return false };
    let (method, detailed) = method_of_effect(e);
    e.analysis.as_ref().is_some_and(|a| {
        filmcraft_render::vfx::analysis_usable(
            a,
            filmcraft_render::vfx::clip_key(it),
            method,
            detailed,
            seq.settings.frame_rate.as_f64(),
            it.duration.seconds(),
        )
    })
}

/// Whether the effect says it is stabilizing but holds nothing the renderer can use and no analysis
/// is running: the clip was trimmed, slipped or re-timed (or the sequence changed) since the
/// analysis, and the Stabilize button has to be pressed again. Effect Controls shows it.
pub fn needs_analysis(s: &Session, clip: ClipId, effect: usize) -> bool {
    let Some((q, it)) = s.active_sequence().and_then(|q| q.find_item(clip).map(|(_, it)| (q, it))) else { return false };
    it.effects.get(effect).is_some_and(flag_on) && !running(s, clip, effect) && !analysis_ready(q, it, effect)
}

/// Flag off, keyframes cleared and the analysis dropped, for a Warp Stabilizer (other effects are
/// left as they are): what anything that invalidates the analysis does.
pub(crate) fn clear_analysis(e: &mut EffectInstance) {
    if e.effect != "warp_stabilizer" {
        return;
    }
    e.analysis = None;
    e.stabilizer_press = None;
    if let Some(p) = e.param_mut("stabilize") {
        p.value = ParamValue::Bool(false);
        p.keyframes.clear();
    } else {
        // A sparse instance saved before the parameter existed has no flag to clear, but the
        // analysis is gone all the same.
        e.params.remove("stabilize");
    }
}

/// One undo step for pressing Stabilize and the analysis finishing: the flag edit and the saved
/// analysis merge while nothing else was edited in between.
fn merge_key(clip: ClipId, effect: usize) -> String {
    format!("stabilize:{}:{effect}", clip.0)
}

/// Set the effect's `stabilize` parameter; turning it off also drops any stored analysis.
fn set_flag(s: &mut Session, clip: ClipId, effect: usize, on: bool, press: Option<Arc<()>>) -> Result<()> {
    let key = merge_key(clip, effect);
    s.edit_sequence_as(if on { "Stabilize Clip" } else { "Stop Stabilizing" }, Some(&key), |q, _, _| {
        let (_, it) = q.find_item_mut(clip).ok_or(filmcraft_edit::EditError::NoItem(clip))?;
        let e = it.effects.get_mut(effect).ok_or_else(|| bad("effects.stabilize", "the effect is gone"))?;
        // A loaded, sparse instance may lack the parameter: insert it from the definition, so the
        // flag the job and the renderer read actually exists.
        if !e.params.contains_key("stabilize")
            && let Some(d) = e.def().and_then(|d| d.param("stabilize"))
        {
            e.params.insert("stabilize".into(), filmcraft_project::Param::new(d.default.clone()));
        }
        if let Some(p) = e.param_mut("stabilize") {
            p.value = ParamValue::Bool(on);
            p.keyframes.clear();
        }
        e.stabilizer_press = press;
        if !on {
            e.analysis = None;
        }
        Ok(())
    })
}

pub(crate) fn method_of_effect(e: &EffectInstance) -> (TrackMethod, bool) {
    let method = match e.params.get("method").map(|p| &p.value) {
        Some(ParamValue::Choice(0)) => TrackMethod::Position,
        _ => TrackMethod::PositionScaleRotation,
    };
    let detailed = matches!(e.params.get("detailed").map(|p| &p.value), Some(ParamValue::Bool(true)));
    (method, detailed)
}

pub(crate) fn method_of(it: &TrackItem, idx: usize) -> (TrackMethod, bool) {
    it.effects.get(idx).map_or((TrackMethod::PositionScaleRotation, false), method_of_effect)
}

fn stabilize(s: &mut Session, p: &Value) -> Result<Value> {
    let clip = clip_p(p, "clip").ok_or_else(|| bad("effects.stabilize", "need `clip`"))?;
    let idx = effect_index(s, clip, p)?;
    let it = check(s, clip, idx)?;
    let seq_id = s.state.active_sequence.ok_or(EngineError::NoSequence)?;
    let (method, detailed) = method_of(&it, idx);
    let project = s.project.clone();
    let provider = s.media.provider(project.clone(), s.services.clone());
    let Some(seq) = project.sequence(seq_id).cloned() else { return Err(EngineError::NoSequence) };
    let Some(item) = seq.find_item(clip).map(|(_, i)| i.clone()) else {
        return Err(bad("effects.stabilize", "the clip is gone"));
    };
    if filmcraft_render::source_size(&project, item.item).is_none() {
        return Err(bad("effects.stabilize", "the clip has no picture to analyse"));
    }
    // The offline slate has video dimensions too: never analyse the placeholder as if it were the
    // clip's footage. A file that is merely missing or made offline is refused here.
    let offline = project
        .item(item.item)
        .and_then(|i| i.as_media())
        .is_some_and(|m| m.offline || matches!(&m.media, MediaRef::File { path } if !std::path::Path::new(path).exists()))
        || s.media.offline_status(item.item).is_some();
    if offline {
        return Err(bad("effects.stabilize", "the clip's media is offline: relink it before stabilizing"));
    }
    // The browser build has no worker thread to run the analysis off the UI call stack: refusing
    // here keeps a long clip from freezing the page instead of returning control while it runs.
    if cfg!(target_arch = "wasm32") {
        return Err(bad("effects.stabilize", "Warp Stabilizer analysis is not available in the browser build"));
    }
    if running(s, clip, idx) {
        return Err(bad("effects.stabilize", "this clip is already being stabilized"));
    }
    // a job whose effect stopped stabilizing is on its way out: it must not store into this press
    for pj in s.stabilizer_jobs.iter().filter(|j| j.clip == clip && resolve(s, j).is_none()) {
        stop_pending(s, pj);
    }
    // Before changing the effect: the id allocator handles a job holding `u64::MAX`, and the
    // identity lets the job follow its effect if the stack changes.
    let id = s.next_job_id();
    let previous = item.effects.get(idx).cloned();
    let identity = effect_identity(item.effects.get(idx).ok_or_else(|| bad("effects.stabilize", "the effect is gone"))?);
    // every check that can refuse the press is above: a refused press leaves no flag and no undo
    // entry. The flag is on while the analysis runs and stays on afterwards, so the renderer uses
    // the stored path; touching another parameter clears it (and stops the job)
    let press = Arc::new(());
    set_flag(s, clip, idx, true, Some(press.clone()))?;
    // the same cap as the analysis itself
    // The analysis samples at the sequence rate, but never below 1 fps (a 0.5 fps sequence is
    // analysed at 1 fps), so the job's total matches the frames the renderer decodes.
    let frames = ((item.duration.seconds() * seq.settings.frame_rate.as_f64().max(1.0)).round().max(1.0) as u64).clamp(1, 20_000);
    let job =
        crate::Job { id, kind: crate::JobKind::Other, label: format!("Stabilizing {}", item.name), progress: Default::default(), result: Default::default() };
    job.progress.total.store(frames, Ordering::Relaxed);
    let prog = job.progress.clone();
    let guard_prog = prog.clone();
    let (p_for_frames, status) = (prog.clone(), prog.clone());
    let stop = Arc::new(AtomicBool::new(false));
    let stop_for_run = stop.clone();
    let analysis_slot: Arc<Mutex<Option<StabilizerAnalysis>>> = Arc::new(Mutex::new(None));
    let analysis_for_run = analysis_slot.clone();
    let outcome: Arc<Mutex<Option<JobResult>>> = Arc::new(Mutex::new(None));
    let outcome_for_run = outcome.clone();
    // Shared with `poll`: once it publishes the terminal status, the worker's own writes must
    // not land after it. The flag is checked under the status lock the publication takes.
    let settled = Arc::new(AtomicBool::new(false));
    let settled_for_run = settled.clone();
    let start = web_time::Instant::now();
    let run = move || {
        let settled_for_frames = settled_for_run.clone();
        let on_frame = move |k: usize| {
            let done = p_for_frames.done.fetch_add(1, Ordering::Relaxed) + 1;
            write_status(&status.status, &settled_for_frames, || format!("Analysing frame {k} ({done} of {frames})"));
        };
        let analysis = filmcraft_media::cancel::with_cancel(&stop_for_run, || {
            filmcraft_render::vfx::analyze_stabilizer(&project, &seq, &item, &provider, method, detailed, Some(&on_frame))
        });
        let stopped = prog.cancel.load(Ordering::Relaxed) || stop_for_run.load(Ordering::Relaxed);
        let seconds = start.elapsed().as_secs_f64();
        let set_status = |text: String| write_status(&prog.status, &settled_for_run, || text);
        let r = match analysis {
            Some(path) if !stopped => {
                // hand the analysis to `poll`, which saves it into the effect's project data
                *analysis_for_run.lock().unwrap_or_else(|e| e.into_inner()) = Some(path.to_analysis(filmcraft_render::vfx::clip_key(&item), method, detailed));
                set_status(format!("Analysed {frames} frame(s) in {seconds:.1}s"));
                Ok(filmcraft_export::Report {
                    path: String::new(),
                    frames,
                    seconds,
                    bytes: 0,
                    render_fps: frames as f64 / seconds.max(1e-6),
                    extra_files: Vec::new(),
                    ..Default::default()
                })
            }
            _ if stopped => {
                set_status("Stopped".to_string());
                Err("stopped".to_string())
            }
            _ => {
                let msg = "Warp Stabilizer could not analyse this clip".to_string();
                set_status(msg.clone());
                Err(msg)
            }
        };
        // The final job result is published by `poll` once the analysis has been applied or
        // discarded, so `jobs.list` never reports success for a path that was thrown away.
        *outcome_for_run.lock().unwrap_or_else(|e| e.into_inner()) = Some(r);
        prog.finished.store(true, Ordering::Relaxed);
    };
    let run = crate::export_tools::guard_job(guard_prog, job.result.clone(), run);
    s.jobs.push(job);
    s.stabilizer_jobs.push(PendingStabilizer {
        job: id,
        clip,
        effect: idx,
        seq: seq_id,
        epoch: s.document_epoch,
        identity,
        invalidated: false,
        press: press.clone(),
        stop,
        analysis: analysis_slot,
        outcome,
        settled,
    });
    let wait = bool_p(p, "wait").unwrap_or(false);
    if wait {
        run();
        poll(s);
        let failed = s.jobs.iter().find(|j| j.id == id).and_then(|j| j.result.lock().unwrap_or_else(|e| e.into_inner()).clone());
        if let Some(Err(e)) = failed {
            // `poll` has already cleared the flag the press set
            return Err(EngineError::Other(e));
        }
    } else if let Err(e) = crate::export_tools::spawn_job(s, id, "filmcraft-stabilizer", run) {
        // the job never started: forget it, clear the flag so the button can try again, and put
        // back the analysis a previous press had stored instead of losing it
        s.jobs.retain(|j| j.id != id);
        s.stabilizer_jobs.retain(|pj| pj.job != id);
        remember_invalidated(s, seq_id, clip, &press);
        set_flag(s, clip, idx, false, None)?;
        if let Some(old) = previous.and_then(|e| e.analysis)
            && let Some(seq) = s.state.active_sequence
        {
            background_edit(s, seq, clip, idx, |e| {
                e.analysis = Some(old.clone());
                true
            });
        }
        return Err(e);
    }
    let mut out = json!({"job": id, "clip": clip.0, "effect": idx, "frames": frames});
    if !wait {
        out["poll"] = json!("jobs.list");
        out["cancel"] = json!("jobs.cancel");
    }
    Ok(out)
}

fn stop(s: &mut Session, p: &Value) -> Result<Value> {
    let clip = clip_p(p, "clip").ok_or_else(|| bad("effects.stopStabilize", "need `clip`"))?;
    let idx = effect_index(s, clip, p)?;
    check(s, clip, idx)?;
    cancel(s, clip, idx);
    set_flag(s, clip, idx, false, None)?;
    Ok(json!({"stopped": true, "clip": clip.0, "effect": idx}))
}

/// Remove finished analyses from the pending list (the job itself stays in `jobs` for the Events
/// panel / progress UI), save a successful analysis into the effect's project data and report a
/// failure that was not a user stop. A job that ends without an analysis in the effect (failed,
/// stopped, its thread died) clears the flag its press set, so the flag never stays on without an
/// analysis; the clearing joins the press's undo step. An analysis that is still running for an
/// effect that is gone or stopped stabilizing is cancelled.
pub fn poll(s: &mut Session) {
    let mut i = 0;
    while i < s.stabilizer_jobs.len() {
        let (job_id, seq, clip, epoch, identity, press, invalidated) = {
            let pj = &s.stabilizer_jobs[i];
            (pj.job, pj.seq, pj.clip, pj.epoch, pj.identity.clone(), pj.press.clone(), pj.invalidated)
        };
        // The job belongs to the project that started it: a saved copy opened meanwhile may hold
        // the same ids, and must not receive this analysis.
        if epoch != s.document_epoch {
            // The worker may still be running for the old document, but nothing will collect its
            // outcome once this pending entry is gone: publish a terminal result first so
            // `jobs.list` and the Progress panel see it finish instead of staying in Running.
            let pj = &s.stabilizer_jobs[i];
            pj.stop.store(true, Ordering::Relaxed);
            pj.settled.store(true, Ordering::Relaxed);
            if let Some(job) = s.jobs.iter().find(|j| j.id == job_id) {
                *job.result.lock().unwrap_or_else(|e| e.into_inner()) = Some(Err("the document changed while its analysis ran".to_string()));
                // The status bar reads `finished`, not the published result: settle the job here
                // so the old one and its Cancel button leave the bar before the worker exits.
                job.progress.finished.store(true, Ordering::Relaxed);
                *job.progress.status.lock().unwrap_or_else(|e| e.into_inner()) = "the document changed while its analysis ran".to_string();
            }
            s.stabilizer_jobs.remove(i);
            continue;
        }
        // Read the job's state in one borrow, then let it go: saving the analysis needs `&mut s`.
        let (finished, stopped, error, existing) = {
            let Some(job) = s.jobs.iter().find(|j| j.id == job_id) else {
                s.stabilizer_jobs.remove(i);
                continue;
            };
            (
                job.progress.finished.load(Ordering::Relaxed),
                job.progress.cancel.load(Ordering::Relaxed),
                job.progress.error.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                job.result.lock().unwrap_or_else(|e| e.into_inner()).clone(),
            )
        };
        let resolved = resolve(s, &s.stabilizer_jobs[i]);
        if !finished {
            match resolved {
                Some(at) => s.stabilizer_jobs[i].effect = at,
                None => stop_pending(s, &s.stabilizer_jobs[i]),
            }
            i += 1;
            continue;
        }
        let worker = s.stabilizer_jobs[i].outcome.lock().unwrap_or_else(|e| e.into_inner()).take();
        let failed = matches!(worker.as_ref(), Some(Err(_))) || existing.as_ref().is_some_and(|r| r.is_err());
        let analysis = s.stabilizer_jobs[i].analysis.lock().unwrap_or_else(|e| e.into_inner()).take();
        let settled = s.stabilizer_jobs[i].settled.clone();
        s.stabilizer_jobs.remove(i);
        let mut stored = false;
        if !stopped
            && !failed
            && error.is_none()
            && (worker.is_none() || matches!(worker.as_ref(), Some(Ok(_))))
            && let (Some(a), Some(at)) = (analysis, resolved)
        {
            stored = store_analysis(s, seq, clip, at, &identity, &press, a);
        }
        if !stored && let Some(at) = resolved {
            // the press set the flag for this job: unless another job runs for the effect or it
            // still holds a usable analysis (a stopped re-press keeps the previous good result)
            // A later press owns the flag until its own job settles: a finished job whose analysis
            // is still waiting in `poll` counts as pending here, or a stopped earlier job would
            // clear the newer press's flag before its result is stored.
            let others = s
                .stabilizer_jobs
                .iter()
                .any(|o| o.clip == clip && resolve(s, o) == Some(at) && (unfinished(s, o) || o.analysis.lock().unwrap_or_else(|e| e.into_inner()).is_some()));
            let usable = s.project.sequence(seq).and_then(|q| q.find_item(clip).map(|(_, it)| analysis_ready(q, it, at))).unwrap_or(false);
            if !others && !usable {
                clear_flag(s, seq, clip, at, &press);
            }
        }
        if !invalidated && Arc::strong_count(&press) > 1 {
            remember_invalidated(s, seq, clip, &press);
        }
        // Publish the final result only now: an analysis that was discarded must not read as a
        // successful job.
        let published = if stopped {
            Some(Err("stopped".to_string()))
        } else if stored {
            worker
        } else {
            match worker {
                Some(Ok(_)) => Some(Err("the analysis was discarded".to_string())),
                other => other.or(existing),
            }
        };
        if let Some(job) = s.jobs.iter().find(|j| j.id == job_id) {
            // The terminal status comes from what the session did with the result, not from the
            // worker: an analysis that was rejected must not leave a success text on the job.
            settled.store(true, Ordering::Relaxed);
            let status = match &published {
                Some(Ok(_)) => "Stabilized".to_string(),
                Some(Err(e)) if e == "stopped" => "Stopped".to_string(),
                Some(Err(e)) => format!("Warp Stabilizer: {e}"),
                None => "Stopped".to_string(),
            };
            *job.progress.status.lock().unwrap_or_else(|e| e.into_inner()) = status;
            *job.result.lock().unwrap_or_else(|e| e.into_inner()) = published;
        }
        if s.state.active_sequence != Some(seq) {
            continue;
        }
        if !stopped && (failed || error.is_some()) {
            let msg = error.unwrap_or_else(|| "Warp Stabilizer analysis failed".into());
            s.error_toast("effects.stabilize", format!("Warp Stabilizer: {msg}"));
        }
    }
}

/// Run `f` on the effect at `effect` of `clip` in sequence `seq`. It folds into the press's undo
/// step while that is the last edit; after any other edit it changes the current project only:
/// a background job finishing must not add an undo step of its own or empty the redo stack.
/// Returns whether the effect was found. `f` returns whether it changed anything.
fn background_edit(s: &mut Session, seq: ItemId, clip: ClipId, effect: usize, f: impl Fn(&mut EffectInstance) -> bool) -> bool {
    let target = |p: &mut filmcraft_project::Project| -> Option<bool> {
        let (_, it) = p.sequence_mut(seq)?.find_item_mut(clip)?;
        let e = it.effects.get_mut(effect).filter(|e| e.effect == "warp_stabilizer")?;
        Some(f(e))
    };
    let key = merge_key(clip, effect);
    if s.history.merge_key.as_deref() == Some(key.as_str()) && s.history.undo.last().is_some_and(|u| u.0 == "Stabilize Clip") {
        let mut found = false;
        if let Err(err) = s.edit_merged("Stabilize Clip", &key, |p, _| {
            found = target(p).is_some();
            Ok(())
        }) {
            s.error_toast("effects.stabilize", format!("Warp Stabilizer: could not save the analysis: {err}"));
            return false;
        }
        return found;
    }
    let mut p = (*s.project).clone();
    let Some(changed) = target(&mut p) else { return false };
    if changed {
        s.project = Arc::new(p);
        s.bump();
    }
    true
}

/// Update history snapshots of the same press, including snapshots where it was at a different slot.
fn patch_history(
    s: &mut Session,
    seq: ItemId,
    clip: ClipId,
    press: &Arc<()>,
    needs: impl Fn(&TrackItem, &EffectInstance, f64) -> bool,
    f: impl Fn(&mut EffectInstance),
) {
    for (_, snap, _, display_peer) in s.history.undo.iter_mut().chain(s.history.redo.iter_mut()) {
        let Some(q) = snap.sequence(seq) else { continue };
        let Some((_, it)) = q.find_item(clip) else { continue };
        let fps = q.settings.frame_rate.as_f64();
        let Some(at) = it.effects.iter().position(|e| owns_press(e, press) && needs(it, e, fps)) else { continue };
        let Some((_, it)) = Arc::make_mut(snap).sequence_mut(seq).and_then(|q| q.find_item_mut(clip)) else { continue };
        f(&mut it.effects[at]);
        *display_peer = None;
    }
}

/// Clear the flag (and analysis) of the effect a job set it on, see [`poll`]. Like a stored
/// analysis, it also reaches the history snapshots that show the effect stabilizing without an
/// analysis, so no undo or redo brings the flag back on with nothing behind it.
fn clear_flag(s: &mut Session, seq: ItemId, clip: ClipId, effect: usize, press: &Arc<()>) {
    background_edit(s, seq, clip, effect, |e| {
        if !flag_on(e) {
            return false;
        }
        clear_analysis(e);
        true
    });
    // Even when the current project is already before the press (it was undone), the history
    // snapshots that still show the flag with nothing behind it are settled, so a redo does not
    // bring back a Stabilize state with no job and no path.
    patch_history(s, seq, clip, press, |_, e, _| flag_on(e) && e.analysis.is_none(), clear_analysis);
}

/// Save a finished analysis into the effect, unless the clip changed while it ran (its key no
/// longer matches) or the effect is no longer stabilizing. Returns whether it was saved.
///
/// The press and the analysis are one undo step while nothing else was edited in between. After
/// another edit the analysis is applied to the current project without a history entry (so redo
/// stays) and also to the history snapshots of the sequence where that clip's effect is stabilizing
/// without an analysis, so undoing and redoing the press keeps a consistent state.
fn store_analysis(s: &mut Session, seq: ItemId, clip: ClipId, effect: usize, identity: &EffectInstance, press: &Arc<()>, a: StabilizerAnalysis) -> bool {
    let Some(q) = s.project.sequence(seq) else { return false };
    let Some(current) = q.find_item(clip).map(|(_, it)| it.clone()) else { return false };
    // the effect the job resolved to must still be the one that was analysed (not another
    // Warp Stabilizer of the clip with other settings)
    if !current.effects.get(effect).is_some_and(|e| owns_press(e, press) && flag_on(e) && effect_identity(e) == *identity) {
        return false;
    }
    // Run the same usability check the renderer uses against the sequence as it is now: a rate or
    // length change while the job ran makes the result stale, not successful.
    if !filmcraft_render::vfx::analysis_usable(
        &a,
        filmcraft_render::vfx::clip_key(&current),
        a.method,
        a.detailed,
        q.settings.frame_rate.as_f64(),
        current.duration.seconds(),
    ) {
        return false;
    }
    let put = |e: &mut EffectInstance| {
        e.analysis = Some(a.clone());
        e.stabilizer_press = None;
        true
    };
    if !background_edit(s, seq, clip, effect, put) {
        return false;
    }
    let key = a.clip;
    patch_history(
        s,
        seq,
        clip,
        press,
        |it, e, fps| {
            flag_on(e)
                && effect_identity(e) == *identity
                && e.analysis.is_none()
                && filmcraft_render::vfx::clip_key(it) == key
                && filmcraft_render::vfx::analysis_usable(&a, key, a.method, a.detailed, fps, it.duration.seconds())
        },
        |e| {
            e.analysis = Some(a.clone());
            e.stabilizer_press = None;
        },
    );
    true
}

/// `jobs.cancel` also stops an analysis; [`poll`] then clears the flag its press set (unless the
/// effect still holds a usable analysis). Kept here so the command and the button share one path.
pub fn cancel_job(s: &mut Session, id: u64) {
    if let Some(pj) = s.stabilizer_jobs.iter().find(|j| j.job == id) {
        stop_pending(s, pj);
    }
}

/// Stop analysis after a committed edit has removed its target's stabilization flag.
pub(crate) fn invalidate_job(s: &mut Session, id: u64) {
    if let Some(index) = s.stabilizer_jobs.iter().position(|j| j.job == id) {
        let job = &mut s.stabilizer_jobs[index];
        job.invalidated = true;
        let (seq, clip, press) = (job.seq, job.clip, job.press.clone());
        stop_pending(s, &s.stabilizer_jobs[index]);
        remember_invalidated(s, seq, clip, &press);
    }
}

/// A canceled press can still appear in an undo, redo or transaction snapshot.
pub(crate) struct InvalidatedStabilizer {
    seq: ItemId,
    clip: ClipId,
    press: std::sync::Weak<()>,
}

fn remember_invalidated(s: &mut Session, seq: ItemId, clip: ClipId, press: &Arc<()>) {
    s.invalidated_stabilizers.retain(|old| old.press.strong_count() > 0);
    s.invalidated_stabilizers.push(InvalidatedStabilizer { seq, clip, press: Arc::downgrade(press) });
}

/// Clean the restored project, leaving still-unvisited snapshots and their UndoMark identities intact.
pub(crate) fn restore_invalidated(s: &mut Session) {
    let project = &mut s.project;
    s.invalidated_stabilizers.retain(|canceled| {
        let Some(press) = canceled.press.upgrade() else { return false };
        let at =
            project.sequence(canceled.seq).and_then(|q| q.find_item(canceled.clip)).and_then(|(_, it)| it.effects.iter().position(|e| owns_press(e, &press)));
        if let Some(at) = at
            && let Some((_, it)) = Arc::make_mut(project).sequence_mut(canceled.seq).and_then(|q| q.find_item_mut(canceled.clip))
        {
            let effect = &mut it.effects[at];
            if effect.analysis.is_none() {
                clear_analysis(effect);
            } else {
                effect.stabilizer_press = None;
            }
        }
        true
    });
}

/// A pending analysis the tests drive by hand (no worker thread): `finished` jobs carry `result`
/// and `analysis` as a worker would have left them.
#[cfg(test)]
pub(crate) fn pending_for_test(
    s: &mut Session,
    clip: ClipId,
    effect: usize,
    finished: bool,
    analysis: Option<StabilizerAnalysis>,
    result: Option<std::result::Result<filmcraft_export::Report, String>>,
) -> u64 {
    let id = s.jobs.iter().map(|j| j.id).max().unwrap_or(0) + 1;
    let job = crate::Job { id, kind: crate::JobKind::Other, label: "Stabilizing".into(), progress: Default::default(), result: Default::default() };
    job.progress.finished.store(finished, Ordering::Relaxed);
    *job.result.lock().unwrap_or_else(|e| e.into_inner()) = result;
    s.jobs.push(job);
    let seq = s.state.active_sequence.expect("a sequence");
    let press = Arc::new(());
    if let Some(e) = Arc::make_mut(&mut s.project).sequence_mut(seq).and_then(|q| q.find_item_mut(clip)).and_then(|(_, it)| it.effects.get_mut(effect)) {
        e.stabilizer_press = Some(press.clone());
    }
    let identity =
        s.project.sequence(seq).and_then(|q| q.find_item(clip)).and_then(|(_, it)| it.effects.get(effect)).map(effect_identity).unwrap_or_else(|| {
            EffectInstance {
                effect: "warp_stabilizer".into(),
                enabled: true,
                params: Default::default(),
                masks: Default::default(),
                post_fader: false,
                essential: false,
                layer: None,
                analysis: None,
                stabilizer_press: None,
            }
        });
    s.stabilizer_jobs.push(PendingStabilizer {
        job: id,
        clip,
        effect,
        seq,
        epoch: s.document_epoch,
        identity,
        invalidated: false,
        press,
        stop: Arc::new(AtomicBool::new(false)),
        analysis: Arc::new(Mutex::new(analysis)),
        outcome: Arc::new(Mutex::new(None)),
        settled: Arc::new(AtomicBool::new(false)),
    });
    id
}

#[cfg(test)]
mod tests;
