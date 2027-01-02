use craft::theme::MotionChoice;
use craft::theme_store::{Scope, SelectionChange};
use filmcraft_engine::project::ItemId;

use super::{FilmcraftApp, dock, i18n, state};

/// A sequence that had its turn for the kept patching: its tracks then, and what the kept setup gave it, if anything.
pub(crate) struct OfferedPatching {
    video: Vec<filmcraft_project::TrackId>,
    audio: Vec<filmcraft_project::TrackId>,
    given: Option<filmcraft_engine::Targeting>,
}

impl OfferedPatching {
    /// Undo frees a sequence's id and its tracks' ids for the next one, also within one frame: a track id that
    /// changed its kind says `sequence` is that next one.
    fn is_still(&self, sequence: &filmcraft_project::Sequence) -> bool {
        !sequence.video_tracks.iter().any(|t| self.audio.contains(&t.id)) && !sequence.audio_tracks.iter().any(|t| self.video.contains(&t.id))
    }
}

impl FilmcraftApp {
    fn apply_tooltips(&self, ctx: &egui::Context) {
        // Settings ▸ General ▸ Show Tool Tips
        let delay = if self.session.prefs.general.show_tool_tips { 0.5 } else { 1.0e9 };
        ctx.global_style_mut(|s| s.interaction.tooltip_delay = delay);
    }

    /// Settings ▸ Appearance ▸ UI Scale: a fixed scale makes a point that many physical pixels,
    /// whatever scale the system reports. It is applied only when the setting or the system scale
    /// changes, so Ctrl+- / Ctrl++ still zoom the interface for the session; going back to Auto
    /// restores the system's scale.
    fn apply_ui_scale(&mut self, ctx: &egui::Context) {
        let want = self.session.prefs.appearance.ui_scale_factor();
        let native = ctx.native_pixels_per_point().filter(|v| v.is_finite() && *v > 0.0).unwrap_or(1.0);
        if self.applied_ui_scale == Some((want, native)) {
            return;
        }
        let prev = self.applied_ui_scale.replace((want, native));
        match want {
            Some(scale) => ctx.set_zoom_factor(scale / native),
            None if prev.is_some_and(|(p, _)| p.is_some()) => ctx.set_zoom_factor(1.0),
            None => {}
        }
    }

    /// View ▸ Reset Interface Zoom: the scale Settings ▸ Appearance ▸ UI Scale asks for (the
    /// system's with Auto), undoing any session zoom (#2253).
    /// Returns the zoom factor set (egui reports it from the next pass on).
    pub(crate) fn reset_ui_zoom(&mut self, ctx: &egui::Context) -> f32 {
        let native = ctx.native_pixels_per_point().filter(|v| v.is_finite() && *v > 0.0).unwrap_or(1.0);
        let zoom = self.session.prefs.appearance.ui_scale_factor().map_or(1.0, |scale| scale / native);
        ctx.set_zoom_factor(zoom);
        zoom
    }

    /// Point the scrub output at the sequence that is active now (#2633).
    /// [`FilmcraftApp::apply_prefs`] carries the sequence's sample rate to the output, but it
    /// returns early while the settings stay the same, and Settings ▸ Sequence, opening another
    /// project or switching sequences change what the next grain needs without changing them. A
    /// stale rate mixes the grain at the wrong speed; and a stream that is still open keeps the
    /// fill it was opened with, which mixes the sequence that was active then, so another sequence
    /// needs it opened again even at the same rate.
    fn sync_scrub_output(&mut self) {
        let rate = self.session.active_sequence().map(|q| q.settings.sample_rate);
        let sequence = self.session.state.active_sequence;
        if rate == self.scrub_rate && sequence == self.scrub_sequence {
            return;
        }
        let rate_changed = rate != self.scrub_rate;
        self.scrub_rate = rate;
        self.scrub_sequence = sequence;
        if rate_changed {
            let hw = self.session.prefs.audio_hardware.clone();
            if let Some(out) = self.scrub_out.as_mut() {
                out.stop();
                out.configure(&hw, rate);
            }
        }
        self.scrub.device_stopped();
    }

    /// Make the UI follow the settings after they change (theme, tooltips, frame cache budget,
    /// play after rendering, audio device).
    pub fn apply_prefs(&mut self, ctx: &egui::Context) {
        self.apply_ui_scale(ctx);

        if self.applied_prefs.as_ref() == Some(&self.session.prefs) {
            // A sequence can ask the device for another sample rate without touching the
            // preferences: Settings ▸ Sequence, opening another project, switching sequences.
            self.sync_scrub_output();
            return;
        }
        let p = self.session.prefs.clone();
        let prev = self.applied_prefs.take();
        if prev.as_ref().is_none_or(|q| q.general.show_tool_tips != p.general.show_tool_tips) {
            self.apply_tooltips(ctx);
        }
        // The suite holds the motion choice (it seeds from this preference once); a later write of the preference
        // (`prefs.set`, the CLI, an agent) sets the suite's motion, as production's applied it to the running UI.
        if let Some(q) = prev.as_ref()
            && q.appearance.animations != p.appearance.animations
        {
            let motion = if p.appearance.animations { MotionChoice::System } else { MotionChoice::Reduced };
            self.theme.change(Scope::Suite, SelectionChange::motion(motion));
            ctx.request_repaint();
        }
        if prev.as_ref().is_none_or(|q| q.general.interface_language != p.general.interface_language) {
            // `apply_language` maps the code, installs fonts,
            // falls back to English with the status text when the script is not covered, then `set_lang`.
            i18n::apply_language(self, ctx, &p.general.interface_language);
        }
        self.frames.set_cache_budget(p.memory.frame_cache_mb as usize * (1 << 20));
        self.ui.play_after_render = p.timeline.play_after_rendering;
        let hardware_changed = prev.as_ref().is_none_or(|q| q.audio_hardware != p.audio_hardware);
        let pitch_changed = prev.as_ref().is_some_and(|q| q.audio.maintain_pitch_shuttling != p.audio.maintain_pitch_shuttling);
        if hardware_changed {
            if let Some(input) = self.session.voiceover.input.as_mut() {
                input.configure_host(&p.audio_hardware.device_class);
            }
            let rate = self.session.active_sequence().map(|q| q.settings.sample_rate);
            if let Some(a) = self.audio.as_mut() {
                a.stop();
                a.configure(&p.audio_hardware, rate);
            }
            if let Some(out) = self.scrub_out.as_mut() {
                out.stop();
                out.configure(&p.audio_hardware, rate);
            }
            self.scrub.device_stopped();
            self.scrub_rate = rate;
            self.scrub_sequence = self.session.state.active_sequence;
        }
        if (hardware_changed || pitch_changed) && self.playback.playing && self.playback.preroll.is_none() {
            self.playback.anchor_tick = self.session.playhead();
            let now = self.now();
            self.playback.anchor_time = now;
            self.playback.audio_seen = (0, now);
            self.start_audio(now);
        }
        if let Some(note) = self.audio.as_ref().and_then(|a| a.note()) {
            self.ui.status = note;
        }
        if prev.is_none() && !self.workspace_restored {
            // reopen the workspace in use when the app last closed, with the layout it had then.
            // When it names no workspace (a damaged or edited file) and a layout is remembered,
            // nothing is remembered this session: the default layout must not replace it.
            if let Some(w) = dock::find(&self.workspaces, &self.workspaces.current) {
                self.workspace_restored = true;
                self.set_workspace(&w);
                self.restore_remembered_layout(&w);
            } else if self.unrestored_layout.is_none() {
                self.workspace_restored = true;
            }
        }
        self.applied_prefs = Some(p);
    }

    /// Keeps the Timeline as the user set it up ([`state::TimelineSetup`]) across restarts: reads its file before the
    /// first frame, and writes it after a change, once the pointer that drags the change is up. The source patching in
    /// it is also offered to the sequences shown (`offer_kept_patching`).
    pub(super) fn keep_timeline_setup(&mut self, pointer_down: bool, closing: bool) {
        let Some(path) = self.session.prefs_path.as_ref().and_then(|p| p.parent()).map(|d| d.join(state::TimelineSetup::FILE)) else { return };
        if self.timeline_setup.is_none() {
            let saved = state::TimelineSetup::load(&path);
            saved.show(&mut self.ui.timeline, &mut self.ui.extras);
            self.timeline_setup = Some(saved);
        }
        let kept = self.timeline_setup.as_ref().and_then(|saved| saved.source_patching.clone());
        // Only a change made to a sequence while it is shown replaces the kept patching: showing a sequence with
        // fewer tracks, or one set up earlier, does not. The sequence may have been left again, or only just opened,
        // within this frame, so all of them are compared; the shown one counts first.
        let (project, seen) = &self.patching_seen;
        let targeting = &self.session.state.targeting;
        let differs = |id: &ItemId| targeting.get(id).is_some_and(|now| seen.get(id) != Some(now));
        let changed = std::sync::Arc::ptr_eq(project, &self.session.project_instance)
            .then(|| self.session.state.active_sequence.filter(differs).or_else(|| targeting.keys().copied().find(differs)))
            .flatten();
        let patching = changed.and_then(|id| self.session.targeting_setup(id)).or(kept);
        self.offer_kept_patching(patching.as_ref());
        let mut now = state::TimelineSetup::of(&self.ui.timeline, &self.ui.extras);
        now.source_patching = patching;
        if pointer_down {
            return;
        }
        let (project, seen) = &mut self.patching_seen;
        project.clone_from(&self.session.project_instance);
        seen.clone_from(&self.session.state.targeting);
        let retry = closing && self.timeline_setup_unsaved;
        if self.timeline_setup.as_ref() == Some(&now) && !retry {
            return;
        }
        let saved = now.save(&path);
        self.timeline_setup_unsaved = saved.is_err();
        if let Err(e) = saved {
            self.ui.status = format!("saving the Timeline's setup: {e}");
        }
        self.timeline_setup = Some(now);
    }

    /// Gives the shown sequence the kept patching when it is first shown, and not again: a track added later must not
    /// move the patch, which Undo of that track would leave on a track that is gone. A sequence without video or without
    /// audio tracks has had its turn too, and stays one nobody set up.
    fn offer_kept_patching(&mut self, kept: Option<&filmcraft_engine::TargetingSetup>) {
        let (project, offered) = &mut self.patching_offered;
        if !std::sync::Arc::ptr_eq(project, &self.session.project_instance) {
            project.clone_from(&self.session.project_instance);
            offered.clear();
        }
        // A sequence that is gone (Undo of New Sequence) leaves its id and its tracks' ids to the next one, so what
        // the kept setup gave it goes with it. A patching the user changed since stays.
        offered.retain(|id, offer| {
            let there = self.session.project.sequence(*id).is_some_and(|sequence| offer.is_still(sequence));
            if !there && offer.given.is_some() && self.session.state.targeting.get(id) == offer.given.as_ref() {
                self.session.state.targeting.remove(id);
            }
            there
        });
        let Some(id) = self.session.state.active_sequence else { return };
        if offered.contains_key(&id) {
            return;
        }
        let applied = kept.is_some_and(|patching| self.session.apply_targeting_setup(patching));
        let given = applied.then(|| self.session.targeting());
        // taking the kept setup is not a change the user made
        if let Some(given) = &given {
            self.patching_seen.1.insert(id, given.clone());
        }
        let Some(sequence) = self.session.project.sequence(id) else { return };
        let ids = |tracks: &[filmcraft_project::Track]| tracks.iter().map(|t| t.id).collect();
        offered.insert(id, OfferedPatching { video: ids(&sequence.video_tracks), audio: ids(&sequence.audio_tracks), given });
    }

    /// Every sequence has its own Timeline view (zoom, scroll, track heights), as Premiere's
    /// sequence tabs do. `ui.timeline` holds the active sequence's; the views of all sequences are
    /// in `session.state.timeline_views`, which is saved with the project. Each frame this
    /// - gives `ui.timeline` the view of a sequence that has just become active (a sequence shown
    ///   for the first time is fitted, with the track heights last used),
    /// - writes a change made in the panel to the session,
    /// - and takes over a view that was changed in the session (by a command or the control
    ///   channel).
    pub(super) fn sync_timeline_view(&mut self) {
        let Some(active) = self.session.state.active_sequence else {
            self.timeline_view_of = None;
            return;
        };
        let stored = self.session.state.timeline_views.get(&active).copied();

        let v = &mut self.ui.timeline;
        let shown = filmcraft_engine::project::SequenceView {
            pps: v.time.points_per_second,
            scroll: v.time.start.seconds(),
            v_scroll: v.v_scroll,
            a_scroll: v.a_scroll,
            video_track_h: v.video_track_h,
            audio_track_h: v.audio_track_h,
        };
        let show = |v: &mut state::TimelineView, s: filmcraft_engine::project::SequenceView| {
            v.time = craft::timeline::TimeView::new(filmcraft_time::Tick::from_seconds_f64(s.scroll), s.pps);
            (v.v_scroll, v.a_scroll, v.video_track_h, v.audio_track_h) = (s.v_scroll, s.a_scroll, s.video_track_h, s.audio_track_h);
            (v.fit_requested, v.fit_empty) = (false, None);
        };
        if self.timeline_view_of != Some(active) {
            self.timeline_view_of = Some(active);
            match stored.and_then(|s| s.checked()) {
                Some(s) => {
                    show(v, s);
                    self.timeline_view_last = Some(s);
                }
                None => {
                    (v.v_scroll, v.a_scroll) = (0.0, 0.0);
                    (v.fit_requested, v.fit_empty) = (true, None);
                    self.timeline_view_last = None;
                }
            }
        } else if v.fit_requested {
            // the panel has not fitted the sequence yet: nothing to keep
        } else if self.timeline_view_last != Some(shown) {
            self.session.state.timeline_views.insert(active, shown);
            self.timeline_view_last = Some(shown);
        } else if let Some(s) = stored.filter(|s| *s != shown).and_then(|s| s.checked()) {
            show(v, s);
            self.timeline_view_last = Some(s);
            self.session.state.timeline_views.insert(active, s);
        }
    }
}

#[cfg(test)]
mod tests {
    use craft::theme::MotionChoice;
    use craft::theme_store::Scope;

    use serde_json::json;

    use crate::FilmcraftApp;

    /// Writing `appearance.animations` after the suite was seeded sets the suite's motion, so the running UI follows.
    #[test]
    fn the_animations_preference_sets_the_suite_motion() {
        let ctx = egui::Context::default();
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default(), &ctx);
        app.apply_prefs(&ctx);
        app.session.execute("prefs.set", json!({"key": "appearance.animations", "value": false})).unwrap();
        app.apply_prefs(&ctx);
        assert_eq!(app.theme.shown(&Scope::Suite).motion, Some(MotionChoice::Reduced));
        app.session.execute("prefs.set", json!({"key": "appearance.animations", "value": true})).unwrap();
        app.apply_prefs(&ctx);
        assert_eq!(app.theme.shown(&Scope::Suite).motion, Some(MotionChoice::System));
    }
}

#[cfg(test)]
mod kept_patching_tests {
    use filmcraft_engine::{Session, TargetingSetup, project::ItemId};
    use serde_json::json;

    use crate::{FilmcraftApp, state::TimelineSetup};

    /// The app on the demo project with `kept` as the patching in its Timeline file. Each call of
    /// `keep_timeline_setup` stands for a frame, and what runs between two calls arrives in one frame.
    fn app(name: &str, kept: Option<TargetingSetup>) -> (FilmcraftApp, std::path::PathBuf) {
        let data = std::env::temp_dir().join(format!("filmcraft-patching-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&data).unwrap();
        TimelineSetup { source_patching: kept, ..Default::default() }.save(&data.join(TimelineSetup::FILE)).unwrap();
        let mut session = Session::default();
        session.execute("file.openDemoProject", json!({})).unwrap();
        session.prefs_path = Some(data.join("preferences.json"));
        (FilmcraftApp::new(session, &egui::Context::default()), data)
    }

    fn frame(app: &mut FilmcraftApp) {
        app.keep_timeline_setup(false, false);
    }

    fn run(app: &mut FilmcraftApp, command: &str, params: serde_json::Value) {
        app.session.execute(command, params).unwrap();
    }

    /// The places of the video and audio tracks the source goes to.
    fn patched(app: &FilmcraftApp) -> (Option<usize>, Option<usize>) {
        let tg = app.session.targeting();
        let seq = app.session.active_sequence().unwrap();
        (seq.video_tracks.iter().position(|t| Some(t.id) == tg.video_dest), seq.audio_tracks.iter().position(|t| Some(t.id) == tg.audio_dest))
    }

    fn kept_video(app: &FilmcraftApp) -> Option<usize> {
        app.timeline_setup.as_ref().and_then(|setup| setup.source_patching.as_ref()).and_then(|setup| setup.video_dest)
    }

    fn to_v2() -> Option<TargetingSetup> {
        Some(TargetingSetup { video_dest: Some(1), audio_dest: Some(0), ..Default::default() })
    }

    #[test]
    fn the_first_frame_offers_the_kept_patching() {
        let (mut app, data) = app("first-frame", to_v2());
        run(&mut app, "file.newSequence", json!({"video": 2, "audio": 0}));
        frame(&mut app);
        // the sequence has had its turn: its first audio track does not bring the kept setup in
        run(&mut app, "sequence.addTracks", json!({"video": 0, "audio": 1}));
        frame(&mut app);
        assert_eq!(patched(&app), (Some(0), Some(0)));
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn a_change_and_a_switch_of_sequence_in_one_frame_keep_the_change() {
        let (mut app, data) = app("switch", None);
        let a = app.session.state.active_sequence.unwrap();
        run(&mut app, "file.newSequence", json!({"video": 2, "audio": 2}));
        let b: ItemId = app.session.state.active_sequence.unwrap();
        run(&mut app, "sequence.open", json!({"item": a.0}));
        frame(&mut app);
        frame(&mut app);
        // changed, then left: the sequence opened takes it at once
        run(&mut app, "timeline.setTargeting", json!({"track": "V2", "sourcePatch": true}));
        run(&mut app, "sequence.open", json!({"item": b.0}));
        frame(&mut app);
        assert_eq!((kept_video(&app), patched(&app).0), (Some(1), Some(1)));
        // entered, then changed
        run(&mut app, "sequence.open", json!({"item": a.0}));
        frame(&mut app);
        run(&mut app, "sequence.open", json!({"item": b.0}));
        run(&mut app, "timeline.setTargeting", json!({"track": "V1", "sourcePatch": true}));
        frame(&mut app);
        assert_eq!(kept_video(&app), Some(0));
        // going back to a sequence set up earlier replaces nothing
        run(&mut app, "sequence.open", json!({"item": a.0}));
        frame(&mut app);
        assert_eq!(kept_video(&app), Some(0));
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn a_sequence_replaced_within_one_frame_does_not_keep_what_the_kept_setup_gave() {
        let (mut app, data) = app("replaced", to_v2());
        frame(&mut app);
        run(&mut app, "file.newSequence", json!({"video": 3, "audio": 1}));
        frame(&mut app);
        assert_eq!(patched(&app).0, Some(1), "premise: it took the kept setup");
        let undone = app.session.state.active_sequence;
        run(&mut app, "edit.undo", json!({}));
        run(&mut app, "file.newSequence", json!({"video": 1, "audio": 3}));
        frame(&mut app);
        assert_eq!(app.session.state.active_sequence, undone, "premise: the id is used again");
        assert_eq!(patched(&app), (Some(0), Some(0)));
        let seq = app.session.active_sequence().unwrap();
        assert!(seq.all_tracks().all(|t| app.session.targeting().targeted.contains(&t.id)));
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn a_sequence_first_shown_while_the_pointer_is_down_does_not_replace_the_kept_setup() {
        // audio unpatched, so that even a sequence with one video track is changed by taking it
        let (mut app, data) = app("pointer", Some(TargetingSetup { video_dest: Some(1), ..Default::default() }));
        frame(&mut app);
        run(&mut app, "file.newSequence", json!({"video": 1, "audio": 1}));
        app.keep_timeline_setup(true, false);
        assert_eq!(patched(&app), (Some(0), None), "premise: it took what it can of the kept setup");
        frame(&mut app);
        assert_eq!(kept_video(&app), Some(1));
        let _ = std::fs::remove_dir_all(&data);
    }
}
