//! The Warp Stabilizer state invariant: `stabilize` is on only while an analysis runs for the
//! effect or while it holds an analysis the renderer can use.

use filmcraft_project::effect::StabilizerAnalysis;
use filmcraft_project::{ClipId, EffectInstance, ParamValue};
use filmcraft_time::Tick;
use serde_json::json;
use std::sync::atomic::Ordering;

use super::*;

fn demo() -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s
}

/// A demo session whose first V1 clip has Warp Stabilizer applied (not analysed).
fn with_stabilizer() -> (Session, ClipId, usize) {
    let mut s = demo();
    let clip = ClipId(s.active_sequence().unwrap().video_tracks[0].items[0].id.0);
    s.execute("effects.apply", json!({"clips": [clip.0], "effect": "warp_stabilizer"})).unwrap();
    let idx = item(&s, clip).effects.iter().position(|e| e.effect == "warp_stabilizer").unwrap();
    (s, clip, idx)
}

fn item(s: &Session, clip: ClipId) -> TrackItem {
    s.active_sequence().unwrap().find_item(clip).unwrap().1.clone()
}
fn effect(s: &Session, clip: ClipId, idx: usize) -> Option<EffectInstance> {
    item(s, clip).effects.get(idx).cloned()
}
fn flag(s: &Session, clip: ClipId, idx: usize) -> bool {
    effect(s, clip, idx).is_some_and(|e| flag_on(&e))
}
fn analysis(s: &Session, clip: ClipId, idx: usize) -> Option<StabilizerAnalysis> {
    effect(s, clip, idx).and_then(|e| e.analysis)
}
fn press(s: &mut Session, clip: ClipId, idx: usize) {
    s.execute("effects.stabilize", json!({"clip": clip.0, "effect": idx, "wait": true})).unwrap();
}
/// An analysis that matches the clip as it is now (a blank path of the right length).
fn fake_analysis(s: &Session, clip: ClipId) -> StabilizerAnalysis {
    let it = item(s, clip);
    let fps = s.active_sequence().unwrap().settings.frame_rate.as_f64();
    let frames = (it.duration.seconds() * fps).round() as usize;
    let steps = filmcraft_project::effect::pack_steps(&vec![[0.0; 4]; frames - 1]);
    StabilizerAnalysis {
        clip: filmcraft_render::vfx::clip_key(&it),
        fps,
        width: 64,
        height: 36,
        method: TrackMethod::PositionScaleRotation,
        detailed: false,
        identity: filmcraft_project::effect::steps_identity(&steps),
        steps,
    }
}
/// Turn the flag on by hand, as the press does (without analysing).
fn flag_by_hand(s: &mut Session, clip: ClipId, idx: usize) {
    set_flag(s, clip, idx, true, None).unwrap();
}
fn failed() -> Option<std::result::Result<filmcraft_export::Report, String>> {
    Some(Err("could not analyse".into()))
}

#[test]
fn set_param_turns_stabilize_on_only_with_a_usable_analysis() {
    let (mut s, clip, idx) = with_stabilizer();
    let on = |s: &mut Session, keyframe: bool| {
        s.execute("effects.setParam", json!({"clip": clip.0, "effect": idx, "param": "stabilize", "value": true, "keyframe": keyframe}))
    };
    let e = on(&mut s, false).unwrap_err().to_string();
    assert!(e.contains("no analysis") && e.contains("effects.stabilize"), "{e}");
    assert!(on(&mut s, true).is_err(), "keyframing it on is refused the same way");
    assert!(!flag(&s, clip, idx));
    press(&mut s, clip, idx);
    assert!(flag(&s, clip, idx));
    // off keeps the analysis, so on works again while it is usable
    s.execute("effects.setParam", json!({"clip": clip.0, "effect": idx, "param": "stabilize", "value": false})).unwrap();
    assert!(!flag(&s, clip, idx));
    assert!(analysis(&s, clip, idx).is_some());
    on(&mut s, false).unwrap();
    assert!(flag(&s, clip, idx));
    // a trimmed clip no longer matches the analysis: it cannot be switched on from the old one
    s.execute("effects.setParam", json!({"clip": clip.0, "effect": idx, "param": "stabilize", "value": false})).unwrap();
    let sid = s.state.active_sequence.unwrap();
    Arc::make_mut(&mut s.project).sequence_mut(sid).unwrap().find_item_mut(clip).unwrap().1.source_in += Tick(1);
    assert!(on(&mut s, false).is_err());
    assert!(!flag(&s, clip, idx));
}

#[test]
fn companions_need_their_own_usable_analysis_to_switch_on() {
    let (mut s, a, idx) = with_stabilizer();
    let items = &s.active_sequence().unwrap().video_tracks[0].items;
    let (b, c) = (items[1].id, items[2].id);
    s.execute("effects.apply", json!({"clips": [b.0, c.0], "effect": "warp_stabilizer"})).unwrap();
    let sid = s.state.active_sequence.unwrap();
    for clip in [a, b] {
        let stored = fake_analysis(&s, clip);
        let seq = Arc::make_mut(&mut s.project).sequence_mut(sid).unwrap();
        seq.find_item_mut(clip).unwrap().1.effect_mut("warp_stabilizer").unwrap().analysis = Some(stored);
    }
    let on = json!({"clip": a.0, "effect": idx, "param": "stabilize", "value": true, "with": [b.0, c.0]});
    let result = s.execute("effects.setParam", on.clone()).unwrap();
    let bi = item(&s, b).effects.iter().position(|e| e.effect == "warp_stabilizer").unwrap();
    assert_eq!(result["skipped"][0]["clip"], c.0);
    assert!(flag(&s, a, idx) && flag(&s, b, bi));
    assert!(!flag_on(item(&s, c).effect("warp_stabilizer").unwrap()));
    s.execute("edit.undo", json!({})).unwrap();
    assert!(!flag(&s, a, idx) && !flag(&s, b, bi));
    Arc::make_mut(&mut s.project).sequence_mut(sid).unwrap().find_item_mut(b).unwrap().1.source_in += Tick(1);
    let stale = effect(&s, b, bi);
    let result = s.execute("effects.setParam", on).unwrap();
    assert_eq!(result["skipped"].as_array().unwrap().len(), 2);
    assert_eq!(effect(&s, b, bi), stale);
}

#[test]
fn clamped_companion_edit_cancels_the_job_before_it_can_match_an_identical_neighbour() {
    let (mut s, a, idx) = with_stabilizer();
    let b = s.active_sequence().unwrap().video_tracks[0].items[1].id;
    s.execute("effects.apply", json!({"clips": [b.0], "effect": "warp_stabilizer"})).unwrap();
    let bi = item(&s, b).effects.iter().position(|e| e.effect == "warp_stabilizer").unwrap();
    flag_by_hand(&mut s, b, bi);
    let sid = s.state.active_sequence.unwrap();
    let effects = &mut Arc::make_mut(&mut s.project).sequence_mut(sid).unwrap().find_item_mut(b).unwrap().1.effects;
    effects[bi].param_mut("smoothness").unwrap().value = ParamValue::Float(1000.0);
    effects.insert(bi + 1, effects[bi].clone());
    let neighbour = effect(&s, b, bi + 1);
    let job = pending_for_test(&mut s, b, bi, false, None, None);
    assert!(running(&s, b, bi));
    // The positive delta clamps at the cap. Only the flag distinguishes the edited instance.
    let edit = json!({"clip": a.0, "effect": idx, "param": "smoothness", "value": 75.0, "with": [b.0]});
    s.execute("effects.setParam", edit).unwrap();
    assert!(!flag(&s, b, bi));
    assert_eq!(effect(&s, b, bi + 1), neighbour);
    assert!(s.jobs.iter().find(|j| j.id == job).unwrap().progress.cancel.load(Ordering::Relaxed));
    poll(&mut s);
    assert!(!running(&s, b, bi + 1));
    // Undo while its worker is still stopping. The original and the neighbor had identical settings.
    s.execute("edit.undo", json!({})).unwrap();
    assert!(!flag(&s, b, bi));
    assert_eq!(effect_identity(&effect(&s, b, bi).unwrap()), effect_identity(neighbour.as_ref().unwrap()));
    assert_eq!(effect(&s, b, bi + 1), neighbour);

    s.jobs.iter().find(|j| j.id == job).unwrap().progress.finished.store(true, Ordering::Relaxed);
    poll(&mut s);
    s.execute("edit.redo", json!({})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    assert!(!flag(&s, b, bi));
    assert_eq!(effect(&s, b, bi + 1), neighbour);
}

#[test]
fn invalidated_press_clears_older_undo_snapshot_after_removing_equal_neighbour() {
    let (mut s, clip, idx) = with_stabilizer();
    flag_by_hand(&mut s, clip, idx);
    let sid = s.state.active_sequence.unwrap();
    let effects = &mut Arc::make_mut(&mut s.project).sequence_mut(sid).unwrap().find_item_mut(clip).unwrap().1.effects;
    effects.insert(idx + 1, effects[idx].clone());
    let neighbour = effect(&s, clip, idx);
    let job = pending_for_test(&mut s, clip, idx + 1, false, None, None);

    // The original effect is now in the slot occupied by its neighbor in the older snapshot.
    s.execute("effects.remove", json!({"clip": clip.0, "index": idx})).unwrap();
    assert!(running(&s, clip, idx));
    s.execute("effects.setParam", json!({"clip": clip.0, "effect": idx, "param": "smoothness", "value": 75.0})).unwrap();
    assert!(s.jobs.iter().find(|j| j.id == job).unwrap().progress.cancel.load(Ordering::Relaxed));
    s.jobs.iter().find(|j| j.id == job).unwrap().progress.finished.store(true, Ordering::Relaxed);
    poll(&mut s);

    s.execute("edit.undo", json!({})).unwrap();
    assert!(!flag(&s, clip, idx));
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(effect(&s, clip, idx), neighbour);
    assert!(!flag(&s, clip, idx + 1));
    assert_eq!(effect_identity(&effect(&s, clip, idx + 1).unwrap()), effect_identity(neighbour.as_ref().unwrap()));
}

#[test]
fn finished_press_skips_history_with_different_effect_settings() {
    let (mut s, clip, idx) = with_stabilizer();
    flag_by_hand(&mut s, clip, idx);
    let result = fake_analysis(&s, clip);
    let job = pending_for_test(&mut s, clip, idx, false, Some(result), None);
    s.edit_sequence("Disable effect", |seq, _, _| {
        seq.find_item_mut(clip).unwrap().1.effects[idx].enabled = false;
        Ok(())
    })
    .unwrap();
    assert_eq!(s.undo().as_deref(), Some("Disable effect"));

    s.jobs.iter().find(|j| j.id == job).unwrap().progress.finished.store(true, Ordering::Relaxed);
    poll(&mut s);
    assert!(analysis(&s, clip, idx).is_some());
    assert_eq!(s.redo().as_deref(), Some("Disable effect"));
    assert!(!effect(&s, clip, idx).unwrap().enabled);
    assert!(analysis(&s, clip, idx).is_none());
    assert!(!flag(&s, clip, idx));
}

#[test]
fn rolled_back_stabilizer_parameter_group_does_not_restore_a_cancelled_press() {
    let (mut s, clip, idx) = with_stabilizer();
    flag_by_hand(&mut s, clip, idx);
    pending_for_test(&mut s, clip, idx, false, None, None);
    let original = effect_identity(&effect(&s, clip, idx).unwrap());

    let result: crate::Result<()> = s.edit_group("Parameter group", |s| {
        s.execute("effects.setParam", json!({"clip": clip.0, "effect": idx, "param": "smoothness", "value": 75.0}))?;
        Err(EngineError::NoSequence)
    });
    assert!(matches!(result, Err(EngineError::NoSequence)));
    assert_eq!(effect_identity(&effect(&s, clip, idx).unwrap()), original);
    assert!(!flag(&s, clip, idx));
    assert!(!running(&s, clip, idx));
}

#[test]
fn companion_edits_stop_only_the_accepted_stabilizer_slot() {
    for (param, value) in [("smoothness", json!(75.0)), ("stabilize", json!(false))] {
        let (mut s, a, idx) = with_stabilizer();
        let b = s.active_sequence().unwrap().video_tracks[0].items[1].id;
        s.execute("effects.apply", json!({"clips": [b.0], "effect": "brightness_contrast"})).unwrap();
        let locked = s.active_sequence().unwrap().video_tracks[1].items[0].id;
        s.execute("effects.apply", json!({"clips": [b.0, locked.0], "effect": "warp_stabilizer"})).unwrap();
        let bi = item(&s, b).effects.iter().position(|e| e.effect == "warp_stabilizer").unwrap();
        let li = item(&s, locked).effects.iter().position(|e| e.effect == "warp_stabilizer").unwrap();
        assert_ne!(idx, bi);
        let stored = fake_analysis(&s, b);
        let sid = s.state.active_sequence.unwrap();
        Arc::make_mut(&mut s.project).sequence_mut(sid).unwrap().find_item_mut(b).unwrap().1.effects[bi].analysis = Some(stored.clone());
        flag_by_hand(&mut s, b, bi);
        flag_by_hand(&mut s, locked, li);
        Arc::make_mut(&mut s.project).sequence_mut(sid).unwrap().video_tracks[1].locked = true;
        let job = pending_for_test(&mut s, b, bi, false, None, None);
        pending_for_test(&mut s, locked, li, false, None, None);
        let edit = json!({"clip": a.0, "effect": idx, "param": param, "value": value, "with": [b.0, locked.0]});
        let result = s.execute("effects.setParam", edit).unwrap();
        assert_eq!(result["skipped"][0]["clip"], locked.0);
        assert!(flag(&s, locked, li) && running(&s, locked, li));
        assert!(!flag(&s, b, bi));
        assert_eq!(analysis(&s, b, bi), (param == "stabilize").then_some(stored));
        assert!(s.jobs.iter().find(|j| j.id == job).unwrap().progress.cancel.load(Ordering::Relaxed));
    }
}

#[test]
fn set_param_off_stops_a_running_analysis() {
    let (mut s, clip, idx) = with_stabilizer();
    flag_by_hand(&mut s, clip, idx);
    let job = pending_for_test(&mut s, clip, idx, false, None, None);
    assert!(running(&s, clip, idx));
    s.execute("effects.setParam", json!({"clip": clip.0, "effect": idx, "param": "stabilize", "value": false})).unwrap();
    assert!(s.jobs.iter().find(|j| j.id == job).unwrap().progress.cancel.load(Ordering::Relaxed));
    assert!(!running(&s, clip, idx));
}

#[test]
fn every_reset_of_warp_stabilizer_clears_the_flag_and_the_analysis() {
    let (mut s, clip, idx) = with_stabilizer();
    for reset in [json!({"clip": clip.0, "effect": idx, "param": "smoothness"}), json!({"clip": clip.0, "effect": idx, "param": "stabilize"})] {
        press(&mut s, clip, idx);
        assert!(flag(&s, clip, idx) && analysis(&s, clip, idx).is_some());
        s.execute("effects.resetParam", reset).unwrap();
        assert!(!flag(&s, clip, idx), "the flag goes with the analysis");
        assert!(analysis(&s, clip, idx).is_none());
    }
    press(&mut s, clip, idx);
    s.execute("effects.reset", json!({"clip": clip.0, "index": idx})).unwrap();
    assert!(!flag(&s, clip, idx) && analysis(&s, clip, idx).is_none());
}

#[test]
fn presets_never_carry_or_bring_an_analysis() {
    let (mut s, a, ai) = with_stabilizer();
    let b = ClipId(s.active_sequence().unwrap().video_tracks[0].items[1].id.0);
    s.execute("effects.apply", json!({"clips": [b.0], "effect": "warp_stabilizer"})).unwrap();
    press(&mut s, a, ai);
    // saving drops the analysis and the flag, so a preset file never holds clip data
    s.execute("presets.save", json!({"clip": a.0, "name": "steady", "keyframes": "none", "effects": [ai]})).unwrap();
    let saved = s.presets.user.iter().find(|p| p.name == "steady").unwrap().clone();
    assert!(saved.effects[0].analysis.is_none() && !flag_on(&saved.effects[0]));
    assert!(!serde_json::to_string(&saved).unwrap().contains("\"analysis\""), "no `analysis` key in a saved preset");
    // a preset file from elsewhere may carry one: applying it must not bring it along
    let mut tainted = saved.clone();
    tainted.name = "tainted".into();
    tainted.effects[0].analysis = Some(analysis(&s, a, ai).unwrap());
    if let Some(p) = tainted.effects[0].param_mut("stabilize") {
        p.value = ParamValue::Bool(true);
    }
    s.presets.user.push(tainted);
    s.execute("presets.apply", json!({"preset": "tainted", "clips": [b.0]})).unwrap();
    let applied: Vec<_> = item(&s, b).effects.into_iter().filter(|e| e.effect == "warp_stabilizer").collect();
    assert!(applied.iter().all(|e| e.analysis.is_none() && !flag_on(e)), "presets.apply");
}

#[test]
fn a_refused_press_leaves_no_flag_and_no_undo_entry() {
    let (mut s, clip, idx) = with_stabilizer();
    let undo = s.history.undo.len();
    // no picture: the clip's media is gone
    let sid = s.state.active_sequence.unwrap();
    let media = item(&s, clip).item;
    Arc::make_mut(&mut s.project).sequence_mut(sid).unwrap().find_item_mut(clip).unwrap().1.item = filmcraft_project::ItemId(media.0 + 9_999);
    let undo_after_setup = s.history.undo.len();
    assert_eq!(undo, undo_after_setup);
    assert!(s.execute("effects.stabilize", json!({"clip": clip.0, "effect": idx, "wait": true})).is_err());
    assert!(!flag(&s, clip, idx));
    assert_eq!(s.history.undo.len(), undo, "a refused press is not an undo step");
    // already running
    Arc::make_mut(&mut s.project).sequence_mut(sid).unwrap().find_item_mut(clip).unwrap().1.item = media;
    flag_by_hand(&mut s, clip, idx);
    pending_for_test(&mut s, clip, idx, false, None, None);
    let undo = s.history.undo.len();
    let e = s.execute("effects.stabilize", json!({"clip": clip.0, "effect": idx, "wait": true})).unwrap_err().to_string();
    assert!(e.contains("already"), "{e}");
    assert_eq!(s.history.undo.len(), undo);
}

/// A press whose analysis thread can't start leaves nothing of itself: no job, no flag, and the
/// analysis stored before it.
#[test]
fn a_press_whose_thread_is_refused_leaves_no_job_and_keeps_the_stored_analysis() {
    let (mut s, clip, idx) = with_stabilizer();
    let stored = fake_analysis(&s, clip);
    let sid = s.state.active_sequence.unwrap();
    Arc::make_mut(&mut s.project).sequence_mut(sid).unwrap().find_item_mut(clip).unwrap().1.effects[idx].analysis = Some(stored.clone());
    let jobs = s.jobs.len();
    crate::export_tools::REFUSE_NEXT_SPAWN.set(true);
    assert!(s.execute("effects.stabilize", json!({"clip": clip.0, "effect": idx})).is_err());
    assert_eq!(s.jobs.len(), jobs, "the job is forgotten");
    assert!(s.stabilizer_jobs.is_empty());
    assert!(!flag(&s, clip, idx));
    assert_eq!(analysis(&s, clip, idx), Some(stored));
}

#[test]
fn cancelling_a_job_refuses_a_fractional_id() {
    let mut s = Session::default();
    let e = s.execute("jobs.cancel", json!({ "job": 1.5 })).unwrap_err().to_string();
    assert!(e.contains("need `job`"), "{e}");
    // An integer-valued float is still an ID, so it reaches the lookup instead of being refused.
    let e = s.execute("jobs.cancel", json!({ "job": 1.0 })).unwrap_err().to_string();
    assert!(e.contains("no such job"), "{e}");
    // 2^64 is not a u64: saturating it would target u64::MAX instead.
    let e = s.execute("jobs.cancel", json!({ "job": 18446744073709551616.0 })).unwrap_err().to_string();
    assert!(e.contains("need `job`"), "{e}");
}

#[test]
fn a_failed_stopped_or_dead_analysis_clears_the_flag_it_set_in_the_press_undo_step() {
    // failed: the press and the failure are one undo step
    let (mut s, clip, idx) = with_stabilizer();
    let before = s.history.undo.len();
    flag_by_hand(&mut s, clip, idx);
    pending_for_test(&mut s, clip, idx, true, None, failed());
    poll(&mut s);
    assert!(!flag(&s, clip, idx), "failure clears the flag");
    assert_eq!(s.history.undo.len(), before + 1, "press and failure are one undo step");
    // stopped with jobs.cancel: the worker finishes without an analysis
    let (mut s, clip, idx) = with_stabilizer();
    flag_by_hand(&mut s, clip, idx);
    let job = pending_for_test(&mut s, clip, idx, false, None, None);
    s.execute("jobs.cancel", json!({"job": job})).unwrap();
    let j = s.jobs.iter().find(|j| j.id == job).unwrap();
    j.progress.finished.store(true, Ordering::Relaxed);
    *j.result.lock().unwrap() = failed();
    poll(&mut s);
    assert!(!flag(&s, clip, idx), "a stop clears the flag");
    // a dead worker (the job recorded an error, no analysis)
    let (mut s, clip, idx) = with_stabilizer();
    flag_by_hand(&mut s, clip, idx);
    let job = pending_for_test(&mut s, clip, idx, true, None, None);
    *s.jobs.iter().find(|j| j.id == job).unwrap().progress.error.lock().unwrap() = Some("worker died".into());
    poll(&mut s);
    assert!(!flag(&s, clip, idx));
    // a stopped re-press keeps the previous good result
    let (mut s, clip, idx) = with_stabilizer();
    press(&mut s, clip, idx);
    pending_for_test(&mut s, clip, idx, true, None, failed());
    poll(&mut s);
    assert!(flag(&s, clip, idx) && analysis(&s, clip, idx).is_some(), "a usable analysis keeps the flag");
    // another analysis still runs for the effect
    let (mut s, clip, idx) = with_stabilizer();
    flag_by_hand(&mut s, clip, idx);
    pending_for_test(&mut s, clip, idx, true, None, failed());
    pending_for_test(&mut s, clip, idx, false, None, None);
    poll(&mut s);
    assert!(flag(&s, clip, idx), "the other job still owns the flag");
}

#[test]
fn a_running_analysis_follows_its_effect_when_earlier_effects_are_removed() {
    let (mut s, clip, _) = with_stabilizer();
    for e in ["gaussian_blur", "brightness_contrast"] {
        s.execute("effects.apply", json!({"clips": [clip.0], "effect": e})).unwrap();
    }
    // the stabilizer first, then two effects after it: move it to the end by re-applying
    let n = item(&s, clip).effects.len();
    let idx = item(&s, clip).effects.iter().position(|e| e.effect == "warp_stabilizer").unwrap();
    s.execute("effects.remove", json!({"clip": clip.0, "index": idx})).unwrap();
    s.execute("effects.apply", json!({"clips": [clip.0], "effect": "warp_stabilizer"})).unwrap();
    let idx = item(&s, clip).effects.iter().position(|e| e.effect == "warp_stabilizer").unwrap();
    assert_eq!(idx, n - 1);
    flag_by_hand(&mut s, clip, idx);
    let a = fake_analysis(&s, clip);
    let job = pending_for_test(&mut s, clip, idx, false, Some(a), None);
    // two effects before it go away while the analysis runs
    let first = item(&s, clip).effects.iter().position(|e| e.def().is_some_and(|d| !d.intrinsic) && e.effect != "warp_stabilizer").unwrap();
    s.execute("effects.remove", json!({"clip": clip.0, "index": first})).unwrap();
    assert!(running(&s, clip, idx - 1), "the job is found at the effect's new place");
    assert!(!running(&s, clip, idx));
    // it finishes: the analysis lands on the shifted stabilizer, not on whatever is at the old index
    s.jobs.iter().find(|j| j.id == job).unwrap().progress.finished.store(true, Ordering::Relaxed);
    poll(&mut s);
    let now = item(&s, clip).effects.iter().position(|e| e.effect == "warp_stabilizer").unwrap();
    assert_eq!(now, idx - 1);
    assert!(analysis(&s, clip, now).is_some(), "the analysis is on the stabilizer");
    assert!(item(&s, clip).effects.iter().enumerate().all(|(i, e)| i == now || e.analysis.is_none()));
}

#[test]
fn removing_the_stabilizer_cancels_its_running_analysis() {
    let (mut s, clip, idx) = with_stabilizer();
    flag_by_hand(&mut s, clip, idx);
    let job = pending_for_test(&mut s, clip, idx, false, None, None);
    s.execute("effects.remove", json!({"clip": clip.0, "index": idx})).unwrap();
    poll(&mut s);
    assert!(s.jobs.iter().find(|j| j.id == job).unwrap().progress.cancel.load(Ordering::Relaxed), "an analysis of a removed effect is stopped");
    assert!(!running(&s, clip, idx));
}

#[test]
fn a_finished_analysis_never_clears_redo_or_adds_an_undo_step() {
    let (mut s, clip, idx) = with_stabilizer();
    // the press (background analysis), then another edit that is undone again
    flag_by_hand(&mut s, clip, idx);
    let a = fake_analysis(&s, clip);
    let job = pending_for_test(&mut s, clip, idx, false, Some(a), None);
    s.execute("effects.apply", json!({"clips": [clip.0], "effect": "gaussian_blur"})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    assert!(s.history.can_redo());
    let (undo, redo) = (s.history.undo.len(), s.history.redo.len());
    // the analysis finishes now
    s.jobs.iter().find(|j| j.id == job).unwrap().progress.finished.store(true, Ordering::Relaxed);
    poll(&mut s);
    assert!(analysis(&s, clip, idx).is_some(), "stored in the current project");
    assert_eq!((s.history.undo.len(), s.history.redo.len()), (undo, redo), "no history entry, redo kept");
    assert!(s.is_dirty());
    // redoing the other edit brings the analysis along, and undoing both ends before the press
    s.execute("edit.redo", json!({})).unwrap();
    assert!(analysis(&s, clip, idx).is_some(), "the redo state is patched");
    s.execute("edit.undo", json!({})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    assert!(!flag(&s, clip, idx) && analysis(&s, clip, idx).is_none());
}

#[test]
fn moving_a_stabilized_clip_keeps_its_analysis_and_trimming_needs_a_new_one() {
    let (mut s, clip, idx) = with_stabilizer();
    press(&mut s, clip, idx);
    assert!(!needs_analysis(&s, clip, idx));
    let sid = s.state.active_sequence.unwrap();
    // moving it on the timeline (the start is not part of the source range)
    Arc::make_mut(&mut s.project).sequence_mut(sid).unwrap().find_item_mut(clip).unwrap().1.start += Tick::from_seconds_f64(500.0);
    assert!(analysis_ready(s.active_sequence().unwrap(), &item(&s, clip), idx), "a moved clip keeps its analysis");
    assert!(!needs_analysis(&s, clip, idx));
    // a different in-point is a different picture: the Stabilize row says so
    Arc::make_mut(&mut s.project).sequence_mut(sid).unwrap().find_item_mut(clip).unwrap().1.source_in += Tick(1);
    assert!(flag(&s, clip, idx));
    assert!(!analysis_ready(s.active_sequence().unwrap(), &item(&s, clip), idx));
    assert!(needs_analysis(&s, clip, idx));
    // while a new analysis runs it does not
    pending_for_test(&mut s, clip, idx, false, None, None);
    assert!(!needs_analysis(&s, clip, idx));
}

#[test]
fn a_failed_analysis_after_another_edit_leaves_no_flag_in_the_undo_history() {
    let (mut s, clip, idx) = with_stabilizer();
    flag_by_hand(&mut s, clip, idx);
    let job = pending_for_test(&mut s, clip, idx, false, None, None);
    s.execute("effects.apply", json!({"clips": [clip.0], "effect": "gaussian_blur"})).unwrap();
    let redo_before = s.history.redo.len();
    // the analysis fails after the other edit
    let j = s.jobs.iter().find(|j| j.id == job).unwrap();
    j.progress.finished.store(true, Ordering::Relaxed);
    *j.result.lock().unwrap() = failed();
    poll(&mut s);
    assert!(!flag(&s, clip, idx));
    assert_eq!(s.history.redo.len(), redo_before, "no history entry");
    // undoing the other edit must not bring the flag back on with no analysis and no job
    s.execute("edit.undo", json!({})).unwrap();
    assert!(!flag(&s, clip, idx), "undo of the other edit");
    s.execute("edit.redo", json!({})).unwrap();
    assert!(!flag(&s, clip, idx), "redo of the other edit");
}

#[test]
fn a_settled_job_ignores_a_late_worker_status() {
    let (mut s, clip, idx) = with_stabilizer();
    flag_by_hand(&mut s, clip, idx);
    let job = pending_for_test(&mut s, clip, idx, true, None, failed());
    let settled = s.stabilizer_jobs[0].settled.clone();
    let progress = s.jobs.iter().find(|j| j.id == job).unwrap().progress.clone();
    // the document changed under the job: `poll` publishes the terminal status and settles it
    s.document_epoch += 1;
    poll(&mut s);
    let terminal = progress.status.lock().unwrap_or_else(|e| e.into_inner()).clone();
    assert_eq!(terminal, "the document changed while its analysis ran");
    // a worker that finishes after that must not replace the published status with its own
    write_status(&progress.status, &settled, || "Analysed 5 frame(s) in 0.1s".into());
    assert_eq!(*progress.status.lock().unwrap_or_else(|e| e.into_inner()), terminal);
}
