use craft::theme::MotionChoice;
use craft::theme_store::SelectionChange;

use super::{FilmcraftApp, dock, i18n, state};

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
            self.theme.change(SelectionChange::motion(motion));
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
            return;
        }
        let kept = self.timeline_setup.as_ref().and_then(|saved| saved.source_patching.clone());
        self.offer_kept_patching(kept.as_ref());
        let state = &self.session.state;
        let shown = state.active_sequence.map(|id| (self.session.project_instance.clone(), id, state.targeting.get(&id).cloned()));
        // Only a change made to the sequence while it is shown replaces the kept patching: showing a sequence with
        // fewer tracks, or one set up earlier, does not.
        let changed = matches!((&self.patching_seen, &shown), (Some((project, id, before)), Some((project_now, id_now, after)))
            if std::sync::Arc::ptr_eq(project, project_now) && id == id_now && before != after);
        let mut now = state::TimelineSetup::of(&self.ui.timeline, &self.ui.extras);
        now.source_patching = if changed { self.session.targeting_setup().or(kept) } else { kept };
        if pointer_down {
            return;
        }
        self.patching_seen = shown;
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
        offered.retain(|id, given| {
            let there = self.session.project.sequence(*id).is_some();
            if !there && given.is_some() && self.session.state.targeting.get(id) == given.as_ref() {
                self.session.state.targeting.remove(id);
            }
            there
        });
        let Some(id) = self.session.state.active_sequence else { return };
        if offered.contains_key(&id) {
            return;
        }
        let applied = kept.is_some_and(|patching| self.session.apply_targeting_setup(patching));
        offered.insert(id, applied.then(|| self.session.targeting()));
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
        assert_eq!(app.theme.shown().motion, Some(MotionChoice::Reduced));
        app.session.execute("prefs.set", json!({"key": "appearance.animations", "value": true})).unwrap();
        app.apply_prefs(&ctx);
        assert_eq!(app.theme.shown().motion, Some(MotionChoice::System));
    }
}
