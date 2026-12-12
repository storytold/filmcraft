use craft::theme::MotionChoice;
use craft::theme_store::SelectionChange;

use super::{FilmcraftApp, dock, i18n, state};

impl FilmcraftApp {
    /// Persist an explicit control-channel view request before acknowledging it, even before the
    /// sequence's automatic first fit has run.
    pub(crate) fn explicit_timeline_view_edit(&mut self, keep_pending_fit: bool) {
        let Some(active) = self.session.state.active_sequence else { return };
        self.timeline_view_document_epoch = self.session.document_epoch;
        if keep_pending_fit {
            self.tl.track_anim = None;
            let Some(shown) = (filmcraft_engine::project::SequenceView {
                pps: 40.0,
                scroll: 0.0,
                v_scroll: self.ui.timeline.v_scroll,
                a_scroll: self.ui.timeline.a_scroll,
                video_track_h: self.ui.timeline.video_track_h,
                audio_track_h: self.ui.timeline.audio_track_h,
            })
            .checked() else {
                return;
            };
            let pending_fit_changed = self.session.state.timeline_pending_fits.insert(active);
            let previous = self.session.state.timeline_views.insert(active, shown).and_then(|view| view.checked());
            self.timeline_view_of = Some(active);
            self.timeline_view_last = None;
            if previous != Some(shown) || pending_fit_changed {
                self.session.view_changed();
                self.session.sync_persistence();
            }
            return;
        }
        let Some(shown) = (filmcraft_engine::project::SequenceView {
            pps: self.ui.timeline.target_pps,
            scroll: self.ui.timeline.target_scroll,
            v_scroll: self.ui.timeline.v_scroll,
            a_scroll: self.ui.timeline.a_scroll,
            video_track_h: self.ui.timeline.video_track_h,
            audio_track_h: self.ui.timeline.audio_track_h,
        })
        .checked() else {
            return;
        };
        let pending_fit_changed = self.session.state.timeline_pending_fits.remove(&active);
        self.ui.timeline.fit_requested = false;
        self.ui.timeline.fit_empty = None;
        let previous = self.session.state.timeline_views.insert(active, shown).and_then(|view| view.checked());
        self.timeline_view_of = Some(active);
        self.timeline_view_last = Some(shown);
        if previous != Some(shown) || pending_fit_changed {
            self.session.view_changed();
            self.session.sync_persistence();
        }
    }

    /// Before a control-channel patch, make sure the local Timeline buffer belongs to the
    /// active sequence and document. A partial patch must inherit the stored view, not defaults
    /// from a buffer that has not yet been synchronized by a frame.
    pub(crate) fn prepare_timeline_view_for_control_edit(&mut self) {
        let Some(active) = self.session.state.active_sequence else { return };
        if self.timeline_view_of == Some(active) && self.timeline_view_document_epoch == self.session.document_epoch {
            return;
        }
        self.tl.track_anim = None;
        self.timeline_view_of = Some(active);
        self.timeline_view_document_epoch = self.session.document_epoch;
        let stored = self.session.state.timeline_views.get(&active).copied().and_then(|view| view.checked());
        let defaults = state::TimelineView::default();
        let v = &mut self.ui.timeline;
        let place = |v: &mut state::TimelineView, pps: f64, scroll: f64| {
            v.time = craft::timeline::TimeView::new(filmcraft_time::Tick::from_seconds_f64(scroll), pps);
            v.snap_from_time();
        };
        if self.session.state.timeline_pending_fits.contains(&active) {
            let (v_scroll, a_scroll, video_h, audio_h) =
                stored.map_or((0.0, 0.0, defaults.video_track_h, defaults.audio_track_h), |s| (s.v_scroll, s.a_scroll, s.video_track_h, s.audio_track_h));
            (v.v_scroll, v.a_scroll, v.video_track_h, v.audio_track_h) = (v_scroll, a_scroll, video_h, audio_h);
            place(v, 40.0, 0.0);
            (v.fit_requested, v.fit_empty) = (true, None);
            self.timeline_view_last = None;
        } else if let Some(view) = stored {
            place(v, view.pps, view.scroll);
            (v.v_scroll, v.a_scroll, v.video_track_h, v.audio_track_h) = (view.v_scroll, view.a_scroll, view.video_track_h, view.audio_track_h);
            (v.fit_requested, v.fit_empty) = (false, None);
            self.timeline_view_last = Some(view);
        } else {
            place(v, 40.0, 0.0);
            (v.v_scroll, v.a_scroll, v.video_track_h, v.audio_track_h) = (0.0, 0.0, defaults.video_track_h, defaults.audio_track_h);
            (v.fit_requested, v.fit_empty) = (true, None);
            self.timeline_view_last = None;
        }
    }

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
            // reopen the workspace in use when the app last closed
            if let Some(w) = dock::find(&self.workspaces, &self.workspaces.current) {
                self.workspace_restored = true;
                // With no saved workspace data, UiState already starts in the built-in Editing
                // layout. Leave it alone: callers can also configure an initial layout before
                // the first frame (tests, embedded hosts, and new-document startup).
                if !self.workspaces.saved.is_empty() || self.ui.workspace != w {
                    self.set_workspace(&w);
                }
                self.restore_remembered_layout(&w);
            } else if self.unrestored_layout.is_none() {
                self.workspace_restored = true;
            }
        }
        self.applied_prefs = Some(p);
    }

    /// Every sequence has its own Timeline view (zoom, scroll, track heights), as Premiere's
    /// sequence tabs do. `ui.timeline` holds the active sequence's; the views of all sequences are
    /// in `session.state.timeline_views`, which is saved with the project. Each frame this
    /// - gives `ui.timeline` the view of a sequence that has just become active (a sequence shown
    ///   for the first time is fitted, with default track heights),
    /// - writes a change made in the panel to the session,
    /// - and takes over a view that was changed in the session (by a command or the control
    ///   channel).
    pub(crate) fn sync_timeline_view(&mut self) {
        let Some(active) = self.session.state.active_sequence else {
            self.timeline_view_of = None;
            return;
        };
        let stored = self.session.state.timeline_views.get(&active).copied();
        let playback_auto_scroll = self.tl.playback_auto_scroll.take();

        let v = &mut self.ui.timeline;
        let shown = filmcraft_engine::project::SequenceView {
            pps: v.layout_clamp.filter(|(_, applied)| *applied == v.target_pps).map_or(v.target_pps, |(requested, _)| requested),
            scroll: v.target_scroll,
            v_scroll: v.v_scroll,
            a_scroll: v.a_scroll,
            video_track_h: v.video_track_h,
            audio_track_h: v.audio_track_h,
        };
        let show = |v: &mut state::TimelineView, s: filmcraft_engine::project::SequenceView| {
            v.time = craft::timeline::TimeView::new(filmcraft_time::Tick::from_seconds_f64(s.scroll), s.pps);
            v.snap_from_time();
            (v.v_scroll, v.a_scroll, v.video_track_h, v.audio_track_h) = (s.v_scroll, s.a_scroll, s.video_track_h, s.audio_track_h);
            (v.fit_requested, v.fit_empty) = (false, None);
        };
        if self.timeline_view_of != Some(active) {
            self.tl.track_anim = None;
            self.timeline_view_of = Some(active);
            self.timeline_view_document_epoch = self.session.document_epoch;
            // the zoom ceiling is applied by animate_view with the measured content width --
            // clamping here (before the first layout) would use the placeholder width
            match stored.and_then(|s| s.checked()) {
                Some(s) => {
                    if self.session.state.timeline_pending_fits.contains(&active) {
                        (v.v_scroll, v.a_scroll, v.video_track_h, v.audio_track_h) = (s.v_scroll, s.a_scroll, s.video_track_h, s.audio_track_h);
                        v.time = craft::timeline::TimeView::new(filmcraft_time::Tick::from_seconds_f64(0.0), 40.0);
                        v.snap_from_time();
                        (v.fit_requested, v.fit_empty) = (true, None);
                        self.timeline_view_last = None;
                    } else {
                        show(v, s);
                        self.timeline_view_last = Some(s);
                    }
                }
                None => {
                    let d = state::TimelineView::default();
                    (v.v_scroll, v.a_scroll, v.video_track_h, v.audio_track_h) = (0.0, 0.0, d.video_track_h, d.audio_track_h);
                    v.time = craft::timeline::TimeView::new(filmcraft_time::Tick::from_seconds_f64(0.0), 40.0);
                    v.snap_from_time();
                    (v.fit_requested, v.fit_empty) = (true, None);
                    self.timeline_view_last = None;
                }
            }
        } else if !v.fit_requested && self.session.state.timeline_pending_fits.remove(&active) {
            self.session.state.timeline_views.insert(active, shown);
            self.timeline_view_last = Some(shown);
        } else if v.fit_requested {
            // the panel has not fitted the sequence yet: nothing to keep
        } else if self.timeline_view_last != Some(shown) {
            let previous = self.timeline_view_last;
            self.session.state.timeline_views.insert(active, shown);
            self.timeline_view_last = Some(shown);
            // the zoom and scroll are part of the saved session: carry the change into the
            // autosave journal via the view counter (never the revision -- these change on
            // every frame of a drag, and a clean project must stay clean)
            let playing = self.playback.playing;
            let playback_only_scroll = playback_auto_scroll.is_some_and(|(sequence, scroll)| {
                playing
                    && sequence == active
                    && scroll == shown.scroll
                    && previous.is_some_and(|previous| {
                        previous.pps == shown.pps
                            && previous.scroll != shown.scroll
                            && previous.v_scroll == shown.v_scroll
                            && previous.a_scroll == shown.a_scroll
                            && previous.video_track_h == shown.video_track_h
                            && previous.audio_track_h == shown.audio_track_h
                    })
            });
            if !playback_only_scroll && previous.is_some() {
                self.session.view_changed();
            }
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

#[cfg(test)]
mod playback_view_dirty_tests {
    use super::*;
    use filmcraft_engine::Session;

    #[test]
    fn playback_follow_scroll_is_saved_without_marking_the_view_user_dirty() {
        let mut session = Session::default();
        session.execute("file.openDemoProject", serde_json::json!({})).unwrap();
        let active = session.state.active_sequence.unwrap();
        let mut app = FilmcraftApp::new(session, &egui::Context::default());
        app.ui.timeline.fit_requested = false;
        let view = filmcraft_engine::project::SequenceView {
            pps: app.ui.timeline.target_pps,
            scroll: app.ui.timeline.target_scroll,
            v_scroll: app.ui.timeline.v_scroll,
            a_scroll: app.ui.timeline.a_scroll,
            video_track_h: app.ui.timeline.video_track_h,
            audio_track_h: app.ui.timeline.audio_track_h,
        };
        app.timeline_view_of = Some(active);
        app.timeline_view_last = Some(view);
        app.session.state.timeline_views.insert(active, view);
        app.session.saved_view_epoch = app.session.view_epoch;
        app.playback.playing = true;
        app.ui.timeline.target_scroll = view.scroll + 5.0;
        app.tl.playback_auto_scroll = Some((active, app.ui.timeline.target_scroll));

        app.sync_timeline_view();
        assert_eq!(app.session.view_epoch, app.session.saved_view_epoch, "automatic follow does not prompt to save");
        assert_eq!(app.session.state.timeline_views.get(&active).map(|view| view.scroll), Some(view.scroll + 5.0));

        app.ui.timeline.target_scroll += 1.0;
        app.tl.playback_auto_scroll = Some((active, app.ui.timeline.target_scroll - 1.0));
        app.sync_timeline_view();
        assert_ne!(app.session.view_epoch, app.session.saved_view_epoch, "a manual scroll still marks the view unsaved");
    }

    #[test]
    fn completing_an_automatic_first_fit_does_not_mark_the_view_unsaved() {
        let mut session = Session::default();
        session.execute("file.openDemoProject", serde_json::json!({})).unwrap();
        let mut app = FilmcraftApp::new(session, &egui::Context::default());
        app.sync_timeline_view();
        assert!(app.ui.timeline.fit_requested);
        app.session.saved_view_epoch = app.session.view_epoch;

        app.ui.timeline.fit_requested = false;
        app.ui.timeline.target_pps = 73.0;
        app.ui.timeline.target_scroll = 5.0;
        app.sync_timeline_view();

        assert_eq!(app.session.view_epoch, app.session.saved_view_epoch, "the automatic fit establishes a baseline without prompting to save");
        let active = app.session.state.active_sequence.unwrap();
        assert_eq!(app.session.state.timeline_views.get(&active).map(|view| (view.pps, view.scroll)), Some((73.0, 5.0)));
    }

    #[test]
    fn explicit_view_requests_track_pending_fit_membership_even_when_geometry_is_unchanged() {
        let mut session = Session::default();
        session.execute("file.openDemoProject", serde_json::json!({})).unwrap();
        let active = session.state.active_sequence.unwrap();
        let mut app = FilmcraftApp::new(session, &egui::Context::default());
        app.ui.timeline.target_pps = 40.0;
        app.ui.timeline.target_scroll = 0.0;
        let shown = filmcraft_engine::project::SequenceView {
            pps: 40.0,
            scroll: 0.0,
            v_scroll: app.ui.timeline.v_scroll,
            a_scroll: app.ui.timeline.a_scroll,
            video_track_h: app.ui.timeline.video_track_h,
            audio_track_h: app.ui.timeline.audio_track_h,
        };
        app.session.state.timeline_views.insert(active, shown);
        app.session.saved_view_epoch = app.session.view_epoch;

        app.explicit_timeline_view_edit(true);
        let pending_epoch = app.session.view_epoch;
        assert_eq!(pending_epoch, app.session.saved_view_epoch + 1, "adding a pending-fit marker is an unsaved view change");
        assert!(app.session.state.timeline_pending_fits.contains(&active));

        app.explicit_timeline_view_edit(true);
        assert_eq!(app.session.view_epoch, pending_epoch, "repeating the same pending-fit request is a no-op");

        app.explicit_timeline_view_edit(false);
        let cleared_epoch = app.session.view_epoch;
        assert_eq!(cleared_epoch, pending_epoch + 1, "removing a pending-fit marker is an unsaved view change");
        assert!(!app.session.state.timeline_pending_fits.contains(&active));

        app.explicit_timeline_view_edit(false);
        assert_eq!(app.session.view_epoch, cleared_epoch, "repeating a request after the fit is canceled is a no-op");
    }

    #[test]
    fn a_pending_first_fit_keeps_the_requested_track_height_without_inherited_zoom() {
        let mut session = Session::default();
        session.execute("file.openDemoProject", serde_json::json!({})).unwrap();
        let first = session.state.active_sequence.unwrap();
        let first_view =
            filmcraft_engine::project::SequenceView { pps: 91.0, scroll: 27.0, v_scroll: 0.0, a_scroll: 0.0, video_track_h: 60.0, audio_track_h: 60.0 };
        session.state.timeline_views.insert(first, first_view);
        let mut app = FilmcraftApp::new(session, &egui::Context::default());
        app.sync_timeline_view();
        let second = app.session.execute("file.newSequence", serde_json::json!({"name": "Second"})).unwrap()["sequence"].as_u64().unwrap();
        app.sync_timeline_view();
        assert!(app.ui.timeline.fit_requested);
        app.ui.timeline.video_track_h = 80.0;
        app.explicit_timeline_view_edit(true);
        let second = filmcraft_engine::project::ItemId(second);
        let stored = app.session.state.timeline_views.get(&second).copied();
        assert_eq!(stored.map(|view| (view.pps, view.scroll, view.video_track_h)), Some((40.0, 0.0, 80.0)));
        let project = app.session.project.clone();
        let saved_view = app.session.project_view();

        let mut reopened = Session::default();
        reopened.project = project;
        reopened.restore_project_view(saved_view);
        let mut reopened_app = FilmcraftApp::new(reopened, &egui::Context::default());
        reopened_app.sync_timeline_view();
        assert!(reopened_app.ui.timeline.fit_requested);
        assert_eq!(reopened_app.ui.timeline.video_track_h, 80.0);
        assert_eq!(reopened_app.ui.timeline.target_pps, 40.0);
        assert_eq!(reopened_app.ui.timeline.target_scroll, 0.0);
    }
}
