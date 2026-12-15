//! The one drain of the commands the framework fired: every command a key, a menu row, the palette or the automation
//! interface runs reaches `menus::invoke_with_paste` from here, once per frame. The rules a key press adds on top
//! apply to `FireSource::Key` only.

use craft::ui::runtime::commands::{FirePhase, FireSource, Fired};
use serde_json::{Value, json};

use super::{FilmcraftApp, PanelKind, menus};

impl FilmcraftApp {
    /// Runs the commands fired since the last frame, in order. Called on the first logic pass only: that pass owns the
    /// frame's input, and a later pass of the same frame finds `fired` empty, so nothing runs twice.
    pub(crate) fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        // Esc exits cinema mode unconditionally, even when a dialog or text field has focus.
        if self.ui.fullscreen_program && crate::framework::take_window_cancel(ctx) {
            self.ui.fullscreen_program = false;
            let restore = self.ui.cinema_was_fullscreen;
            if let Some(prev) = self.ui.cinema_prev_focus.take() {
                self.ui.focused = prev;
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(restore));
        }
        // Esc cancels a dynamic trim in progress.
        if self.session.trim_play.dynamic.is_some() && crate::framework::take_window_cancel(ctx) {
            let _ = self.session.execute("trim.cancelDynamic", json!({}));
        }
        for fired in std::mem::take(&mut self.fired) {
            self.run_fired(ctx, fired);
        }
        crate::panels::multicam::after_input(self, ctx);
    }

    /// Runs one fired command through the route chain, after the rules of its source.
    fn run_fired(&mut self, ctx: &egui::Context, mut fired: Fired) {
        // The framework's Edit ▸ Delete (bound to Delete and Backspace) is the app's Clear; the engine has no
        // `edit.delete`. Its Select All (`edit.select_all`, Cmd+A when a focused component takes no edit) is the app's
        // `edit.selectAll`, which the panel in focus routes (`menus::invoke`).
        let id = match fired.command.id.as_str() {
            "edit.delete" => "edit.clear".to_string(),
            "edit.select_all" => "edit.selectAll".to_string(),
            other => other.to_string(),
        };
        // The canvas's number keys (`toolOpacity.opacity_<digit>`, registered by the framework on the digits) set a
        // tool's opacity; FilmCraft's tools have none, so a bare digit is the engine's own number-key command: pick
        // camera N (multicam.selectCameraN).
        let id = match id.strip_prefix("toolOpacity.opacity_").and_then(digit_of) {
            Some(n) if (1..=9).contains(&n) && fired.source == FireSource::Key => format!("multicam.selectCamera{n}"),
            _ => id,
        };
        let pasted = fired.pasted.take();
        let mut params = if fired.command.params.is_null() { json!({}) } else { fired.command.params.clone() };
        if fired.source == FireSource::Key && self.apply_key_rules(ctx, &id, fired.phase, &mut params) {
            return;
        }
        // The Text panel toolbar's Extract and Lift clear the transcript
        // selection once they ran, as production's toolbar did; a shortcut, the palette and automation leave it.
        let from_toolbar = matches!(fired.source, FireSource::Pointer | FireSource::Access);
        match menus::invoke_with_paste(self, ctx, &id, params, pasted) {
            Ok(_) if from_toolbar && matches!(id.as_str(), "transcript.extract" | "transcript.lift") => self.ui.transcript_sel = None,
            Ok(_) => {}
            Err(e) => self.ui.status = e,
        }
    }

    /// Whether a dialog is open that owns the keyboard. Some dialogs are modeless or plain egui windows, so the
    /// shortcuts keep running behind them: the playhead ripple delete has no visible selection, so it must not act on
    /// the timeline behind any of them.
    fn dialog_open(&self, ctx: &egui::Context) -> bool {
        let ui = &self.ui;
        self.dialog.is_some()
            || self.ui_error.is_some()
            || self.native_dialog_open()
            // egui `Modal`s
            || ctx.memory(|m| m.top_modal_layer().is_some())
            // the hosted dialogs: forms, prompts and the editors, modal or not
            || !crate::panels::dialogs::host(ctx).with(|host| host.is_empty())
            || ui.clip_dialog.is_some()
            || ui.sync_dialog.is_some()
            || ui.edit_cameras.is_some()
            || ui.guide_dialog.is_some()
            || ui.text_props_dialog.is_some()
            || ui.link_media.is_some()
            || ui.make_offline.is_some()
            || ui.create_proxies.is_some()
            || ui.project_manager.is_some()
            || ui.save_preset.is_some()
            || ui.failed_link.is_some()
            || ui.script.pending_rebind.is_some()
    }

    /// Whether Ripple Delete with nothing selected deletes the clip under the playhead now: the preference is on and
    /// the Timeline in Edit mode has the focus with nothing selected.
    pub(crate) fn playhead_ripple_delete_enabled(&self) -> bool {
        let state = &self.session.state;
        self.session.prefs.timeline.ripple_delete_clip_under_playhead
            && self.ui.mode == crate::state::Mode::Edit
            && self.ui.focused == PanelKind::Timeline
            && self.dialog.is_none()
            && state.selection.is_empty()
            && state.caption_selection.is_empty()
            && state.gap_selection.is_none()
            && state.transition_selection.is_empty()
            && state.edit_points.is_empty()
    }

    /// The rules of a key press. Returns true when the press is consumed here and the command must not run.
    fn apply_key_rules(&mut self, ctx: &egui::Context, id: &str, phase: FirePhase, params: &mut Value) -> bool {
        match phase {
            // No FilmCraft command is momentary: the release of a key runs nothing.
            FirePhase::Release => return true,
            // Transport commands start, stop or toggle playback, so the OS repeats of a held Space would flip
            // Play/Stop many times a second; they run once per press. Stepping, nudging and the rest keep repeating.
            FirePhase::Repeat if is_transport(id) => return true,
            // A held Ctrl+V pastes once: a repeat would paste the same clips again.
            FirePhase::Repeat if id.starts_with("edit.paste") => return true,
            _ => {}
        }
        // Backspace in the History panel is its Delete Redoable Actions (it asks first), not the timeline's Clear.
        if self.ui.focused == PanelKind::History && id == "edit.clear" {
            if let Err(e) = menus::invoke(self, ctx, "history.deleteRedoable", json!({})) {
                self.ui.status = e;
            }
            return true;
        }
        // Clear in the Project panel removes the selected bin when no item is selected (#587).
        if self.ui.focused == PanelKind::Project && id == "project.delete" {
            self.ui.project_panel.rename = None;
            if let Some(p) = crate::panels::project_views::clear_params(&self.session.state.project_selection, self.ui.project_panel.selected_bin) {
                *params = p;
            }
        }
        // Clear and Ripple Delete in Effect Controls never reach the clip (#1354). They remove the selected effect,
        // or the selected mask when no effect is selected; Motion and the other fixed effects cannot be removed. A
        // selection made on a clip the panel no longer shows is stale and removes nothing (#1400 review). With nothing
        // removable selected the key is consumed and does nothing, so a repeated Backspace cannot fall through to
        // `edit.clear` and delete the timeline clip. A transition shown in the panel is the exception: `edit.clear`
        // removes it, as it does from the Timeline, and Ripple Delete is consumed.
        if self.ui.focused == PanelKind::EffectControls && matches!(id, "edit.clear" | "edit.rippleDelete") {
            // Holding Delete after removing keys must not also delete their effect.
            if matches!(phase, FirePhase::Repeat) {
                return true;
            }
            // Select All from a heading leaves focus outside the keyframe lane. Consume the
            // press even if pruning drops every stale key, so it cannot remove the effect.
            if !self.ui.keyframe_selection.is_empty() {
                crate::panels::effect_controls::keys::delete_selection(self);
                return true;
            }
            // the clips the panel shows: the selected video clip and its linked audio clip
            let shown = crate::panels::effect_controls::selected_clips(self);
            let remove = match (&self.session.state.selected_effect, &self.session.state.selected_mask) {
                (Some(e), _) if shown.iter().any(|(c, _, _)| *c == e.clip) => self.session.active_sequence().and_then(|s| {
                    let (_, it) = s.find_item(e.clip)?;
                    let idx = e.index(&it.effects)?;
                    if it.effects.get(idx)?.def().is_some_and(|d| d.intrinsic) {
                        None
                    } else {
                        Some(("effects.remove", json!({"clip": e.clip.0, "index": idx})))
                    }
                }),
                (None, Some(m)) if shown.iter().any(|(c, _, _)| *c == m.clip) => {
                    Some(("masks.remove", json!({"clip": m.clip.0, "effect": m.effect, "mask": m.mask})))
                }
                _ => None,
            };
            let remove = remove.or_else(|| {
                (id == "edit.clear" && shown.is_empty() && crate::panels::transition_controls::selected(self).is_some()).then(|| ("edit.clear", json!({})))
            });
            if let Some((cmd, params)) = remove
                && let Err(e) = menus::invoke(self, ctx, cmd, params)
            {
                self.ui.status = e;
            }
            return true;
        }
        // Ripple Delete with nothing selected deletes the clip under the playhead on the targeted tracks, when the
        // preference is on. One press can move the next clip under the playhead, so repeats must not delete it too.
        if id == "edit.rippleDelete" && self.playhead_ripple_delete_enabled() {
            if matches!(phase, FirePhase::Repeat) {
                return true;
            }
            // Windows sends Shift+Delete as Cut, with no repeat or Delete release, and the framework reads that event as the
            // chord's press. Never use an ambiguous clipboard event to delete a clip that was not selected explicitly.
            let from_cut = self.cut_chords.contains(&true);
            if !from_cut
                && !self.dialog_open(ctx)
                && let Some((track, clip)) = self.session.targeted_clip_at_playhead()
            {
                let (locked, clip) = (track.locked, clip.id.0);
                // The edit can operate on unlocked linked partners, so stop if the chosen track is locked.
                if locked {
                    self.ui.status = tl!("track is locked").into();
                    return true;
                }
                *params = json!({"clip": clip});
            }
        }
        // Copy/Paste in Effect Controls act on the selected keyframes, not the clip (#6443):
        // Copy remembers the selection; Paste duplicates it at the playhead (the first copied
        // key lands on the playhead) through the same copy path as an Alt-drag in the lane,
        // and the copies become the selection.
        if self.ui.focused == PanelKind::EffectControls && id == "edit.copy" && !self.ui.keyframe_selection.is_empty() {
            self.ui.keyframe_clipboard = self.ui.keyframe_selection.clone();
            return true;
        }
        if self.ui.focused == PanelKind::EffectControls && matches!(id, "edit.paste" | "edit.pasteInsert") && !self.ui.keyframe_clipboard.is_empty() {
            let first = self.ui.keyframe_clipboard.iter().map(|k| k.time).min().unwrap_or_default();
            let delta = (self.session.playhead() - first).0;
            match self.session.execute("effects.moveKeyframes", json!({"keyframes": self.ui.keyframe_clipboard, "delta": delta, "copy": true})) {
                Ok(result) => {
                    if let Ok(selection) = serde_json::from_value::<Vec<crate::state::KeyframeRef>>(result["keyframes"].clone()) {
                        self.ui.keyframe_selection = selection;
                    }
                }
                Err(e) => self.ui.status = e.to_string(),
            }
            return true;
        }
        // Mark In/Out and the split marks go to the Source monitor when it has focus.
        if self.ui.focused == PanelKind::Source
            && (matches!(id, "markers.markIn" | "markers.markOut" | "markers.clearInOut")
                || id.starts_with("markers.markSplit")
                || id.starts_with("markers.goToSplit"))
        {
            *params = json!({"target": "source"});
        }
        false
    }
}

/// Whether `events` hold a Cut clipboard event and no Delete key press: Windows' Shift+Delete, which the framework reads
/// as the chord's press.
pub(super) fn is_cut_chord(events: &[egui::Event]) -> bool {
    events.iter().any(|e| matches!(e, egui::Event::Cut)) && !events.iter().any(|e| matches!(e, egui::Event::Key { key: egui::Key::Delete, pressed: true, .. }))
}

/// The digit a `toolOpacity.opacity_<name>` command types: `one` to `nine`, `zero`.
fn digit_of(name: &str) -> Option<u8> {
    ["zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine"].iter().position(|n| *n == name).map(|n| n as u8)
}

/// Whether `id` is a transport command.
fn is_transport(id: &str) -> bool {
    id.starts_with("playback.") || id.starts_with("source.playback.")
}

#[cfg(test)]
mod tests {
    use craft::keymap::CommandRef;
    use craft::ui::runtime::commands::{FirePhase, FireSource, Fired};
    use serde_json::json;

    use crate::FilmcraftApp;

    fn press(app: &mut FilmcraftApp, ctx: &egui::Context, id: &str, phase: FirePhase) {
        app.fired.push(Fired::new(CommandRef::new(id), FireSource::Key, phase, 0.0));
        app.handle_shortcuts(ctx);
    }

    fn demo_app() -> FilmcraftApp {
        let mut session = filmcraft_engine::Session::default();
        session.execute("file.openDemoProject", json!({})).unwrap();
        FilmcraftApp::new(session, &egui::Context::default())
    }

    /// Holding Space sends one press and then OS key repeats: Play/Stop runs once, not once per repeat, or playback
    /// flickers between playing and paused. Frame stepping is meant to be held: its repeats keep running.
    #[test]
    fn held_space_toggles_playback_once() {
        let ctx = egui::Context::default();
        let mut app = demo_app();
        let before = app.playback.playing;
        press(&mut app, &ctx, "playback.toggle", FirePhase::Press);
        let started = app.playback.playing;
        assert_ne!(started, before, "the press toggles playback");
        press(&mut app, &ctx, "playback.toggle", FirePhase::Repeat);
        assert_eq!(app.playback.playing, started, "the first repeat toggles nothing");
        press(&mut app, &ctx, "playback.toggle", FirePhase::Repeat);
        assert_eq!(app.playback.playing, started, "repeats toggle nothing");

        let start = app.session.playhead();
        press(&mut app, &ctx, "playhead.stepForward", FirePhase::Press);
        let first = app.session.playhead();
        assert!(first > start, "the press steps");
        press(&mut app, &ctx, "playhead.stepForward", FirePhase::Repeat);
        assert!(app.session.playhead() > first, "a repeat steps again");
    }

    /// With the preference on and nothing selected, Ripple Delete removes the targeted clip under the playhead once per
    /// press: the repeats of a held key would otherwise delete each clip that slides under the playhead.
    #[test]
    fn held_ripple_delete_removes_the_clip_under_the_playhead_once() {
        let ctx = egui::Context::default();
        let mut app = demo_app();
        for track in ["V2", "V3", "A2", "A3"] {
            app.session.execute("timeline.setTrack", json!({"track": track, "syncLock": false})).unwrap();
        }
        app.session.execute("playhead.set", json!({"seconds": 0.5})).unwrap();
        let clip = app.session.targeted_clip_at_playhead().unwrap().1.id;
        app.session.state.selection.clear();
        app.session.prefs.timeline.ripple_delete_clip_under_playhead = true;
        app.ui.focused = crate::dock::PanelKind::Timeline;
        let present = |app: &FilmcraftApp| app.session.active_sequence().unwrap().find_item(clip).is_some();

        press(&mut app, &ctx, "edit.rippleDelete", FirePhase::Repeat);
        assert!(present(&app), "a repeat deletes nothing");
        press(&mut app, &ctx, "edit.rippleDelete", FirePhase::Press);
        assert!(!present(&app), "the press deletes the clip under the playhead");
    }

    /// The demo with the playhead over a clip on the targeted tracks, the Timeline focused and the preference on.
    fn ripple_app() -> (FilmcraftApp, filmcraft_project::ClipId) {
        let mut app = demo_app();
        for track in ["V2", "V3", "A2", "A3"] {
            app.session.execute("timeline.setTrack", json!({"track": track, "syncLock": false})).unwrap();
        }
        app.session.execute("playhead.set", json!({"seconds": 0.5})).unwrap();
        let clip = app.session.targeted_clip_at_playhead().unwrap().1.id;
        app.session.prefs.timeline.ripple_delete_clip_under_playhead = true;
        app.ui.focused = crate::dock::PanelKind::Timeline;
        (app, clip)
    }

    fn present(app: &FilmcraftApp, clip: filmcraft_project::ClipId) -> bool {
        app.session.active_sequence().unwrap().find_item(clip).is_some()
    }

    #[test]
    fn held_ripple_delete_consumes_repeats_when_clip_under_playhead_is_enabled() {
        let ctx = egui::Context::default();
        // With a selection the repeats of a held key keep running Ripple Delete on it.
        let (mut app, clip) = ripple_app();
        app.session.execute("timeline.select", json!({"clips": [clip.0]})).unwrap();
        press(&mut app, &ctx, "edit.rippleDelete", FirePhase::Repeat);
        assert!(!present(&app, clip), "a repeat still ripples the selection: {}", app.ui.status);

        // With nothing selected the repeat is consumed: it cannot delete the clip under the playhead.
        let (mut app, clip) = ripple_app();
        app.session.state.selection.clear();
        press(&mut app, &ctx, "edit.rippleDelete", FirePhase::Repeat);
        assert!(present(&app, clip), "the repeat is consumed");
    }

    #[test]
    fn clipboard_and_repeat_ripple_delete_cannot_fall_back_after_deselecting() {
        let ctx = egui::Context::default();
        // A press that arrives as a Cut clipboard event, and a key repeat, after the selection was cleared (as an
        // earlier command of the batch may do) cannot fall back to the clip under the playhead.
        for cut in [true, false] {
            let (mut app, clip) = ripple_app();
            app.session.state.selection = vec![clip];
            app.session.state.selection.clear();
            app.cut_chords = [cut, false];
            press(&mut app, &ctx, "edit.rippleDelete", if cut { FirePhase::Press } else { FirePhase::Repeat });
            assert!(present(&app, clip), "cut: {cut}");
        }
    }

    /// In Effect Controls, Copy/Paste act on the selected keyframes (#6443): Copy does not copy
    /// the clip under them, Paste duplicates the keys at the playhead and selects the copies.
    #[test]
    fn copy_paste_in_effect_controls_act_on_selected_keyframes() {
        let ctx = egui::Context::default();
        let mut app = demo_app();
        let clip = app.session.active_sequence().unwrap().video_tracks[0].items[0].id;
        let it = app.session.active_sequence().unwrap().video_tracks[0].items[0].clone();
        for frac in [0.25, 0.5] {
            let t = it.start + filmcraft_time::Tick((it.duration.0 as f64 * frac) as i64);
            app.session.execute("effects.addKeyframe", json!({"clip": clip.0, "effect": "motion", "param": "scale", "time": t.0})).unwrap();
        }
        app.session.execute("timeline.select", json!({"clips": [clip.0]})).unwrap();
        let (ei, times) = {
            let (_, it) = app.session.active_sequence().unwrap().find_item(clip).unwrap();
            let ei = it.effects.iter().position(|e| e.effect == "motion").unwrap();
            let times = it.effects[ei].params["scale"].keyframes.iter().map(|k| k.time).collect::<Vec<_>>();
            (ei, times)
        };
        assert_eq!(times.len(), 2);
        app.ui.focused = crate::dock::PanelKind::EffectControls;
        app.ui.keyframe_selection =
            times.iter().map(|&t| crate::state::KeyframeRef { clip: clip.0, effect: ei, param: "scale".into(), mask: None, time: t }).collect();
        let items_before = app.session.active_sequence().unwrap().video_tracks[0].items.len();

        press(&mut app, &ctx, "edit.copy", FirePhase::Press);
        assert_eq!(app.ui.keyframe_clipboard, app.ui.keyframe_selection);
        assert!(app.session.state.clipboard.is_empty(), "the clip must not be copied");

        // Paste near the clip end: both keys are duplicated (placement clamps inside the clip),
        // the originals stay, and the copies become the selection.
        let target = it.end() - app.session.sequence_rate().frame_duration();
        app.session.execute("playhead.set", json!({"time": target.0})).unwrap();
        press(&mut app, &ctx, "edit.paste", FirePhase::Press);
        let after = {
            let (_, it) = app.session.active_sequence().unwrap().find_item(clip).unwrap();
            let e = it.effects.iter().find(|e| e.effect == "motion").unwrap();
            e.params["scale"].keyframes.iter().map(|k| k.time).collect::<Vec<_>>()
        };
        assert_eq!(after.len(), 4, "originals plus copies: {after:?}");
        assert_eq!(after[..2], times[..], "originals unchanged");
        assert_eq!((after[2] - after[0]).0, (after[3] - after[1]).0, "copies keep the spacing");
        assert_eq!(app.ui.keyframe_selection.len(), 2);
        assert_eq!(app.ui.keyframe_selection[0].time, after[2], "the copies become the selection");
        assert_eq!(app.session.active_sequence().unwrap().video_tracks[0].items.len(), items_before, "no clip was pasted");

        // Away from Effect Controls, Copy is the clip copy again.
        app.ui.focused = crate::dock::PanelKind::Timeline;
        press(&mut app, &ctx, "edit.copy", FirePhase::Press);
        assert!(!app.session.state.clipboard.is_empty(), "timeline Copy copies clips");
    }
}
