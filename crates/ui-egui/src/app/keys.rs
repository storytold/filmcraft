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
        // Copy/Paste in Effect Controls act on the selected keyframes, not the clip (#6443),
        // through the same helpers the menu route uses (`menus::route_command`), so every
        // entry point copies and pastes the lane's keyframes the same way.
        if self.ui.focused == PanelKind::EffectControls && id == "edit.copy" && !self.ui.keyframe_selection.is_empty() {
            menus::copy_selected_keyframes(self);
            return true;
        }
        if self.ui.focused == PanelKind::EffectControls && matches!(id, "edit.paste" | "edit.pasteInsert") && !self.ui.keyframe_clipboard.is_empty() {
            if let Err(e) = menus::paste_copied_keyframes(self) {
                self.ui.status = e;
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

    /// The paste delta is measured in timeline time: on a trimmed, slowed clip a media-time
    /// offset would land the first copy at the wrong playhead position (#6443 review).
    #[test]
    fn keyframe_paste_delta_is_measured_in_timeline_time() {
        let app = demo_app();
        let mut it = app.session.active_sequence().unwrap().video_tracks[0].items[0].clone();
        it.start = filmcraft_time::Tick::from_seconds_f64(10.0);
        it.source_in = filmcraft_time::Tick::from_seconds_f64(1.0);
        let first_media = filmcraft_time::Tick::from_seconds_f64(2.0);
        let playhead = filmcraft_time::Tick::from_seconds_f64(15.0);
        // Half speed: media 2s (1s into the trimmed source) sits at timeline 10 + 1/0.5 = 12s.
        it.speed = 0.5;
        assert_eq!(
            crate::menus::keyframe_paste_delta(&it, &[first_media], playhead),
            filmcraft_time::Tick::from_seconds_f64(3.0).0,
            "at half speed the first key at timeline 12s needs a +3s delta to land on 15s"
        );
        // Double speed: the same key sits at timeline 10 + 1/2 = 10.5s.
        it.speed = 2.0;
        assert_eq!(
            crate::menus::keyframe_paste_delta(&it, &[first_media], playhead),
            filmcraft_time::Tick::from_seconds_f64(4.5).0,
            "at double speed the first key at timeline 10.5s needs a +4.5s delta to land on 15s"
        );
        // Reversed: several copied keys anchor on the earliest timeline position, which
        // is the largest media time. With source_in 0 and a 10s span, the last media
        // tick sits at timeline == start (10s), so a playhead at 15s needs a +5s delta
        // even though the other key's media time (2s) is the smaller one.
        it.speed = 1.0;
        it.reverse = true;
        it.source_in = filmcraft_time::Tick::ZERO;
        it.duration = filmcraft_time::Tick::from_seconds_f64(10.0);
        let last_media = it.source_out() - filmcraft_time::Tick(1);
        assert_eq!(
            crate::menus::keyframe_paste_delta(&it, &[first_media, last_media], playhead),
            filmcraft_time::Tick::from_seconds_f64(5.0).0,
            "on a reversed clip the media-latest key is the timeline-earliest anchor"
        );
    }

    /// Paste refuses when the panel shows another clip than the copied keyframes' clip, when
    /// the placement would clamp to a zero delta, and Paste is enabled in Effect Controls
    /// even though the engine clip clipboard is empty (#6443 review).
    #[test]
    fn keyframe_paste_refuses_another_clip_and_a_zero_delta() {
        let ctx = egui::Context::default();
        let mut app = demo_app();
        let clip_a = app.session.active_sequence().unwrap().video_tracks[0].items[0].id;
        let clip_b = app.session.active_sequence().unwrap().video_tracks[0].items[1].id;
        let it = app.session.active_sequence().unwrap().video_tracks[0].items[0].clone();
        for frac in [0.25, 0.5] {
            let t = it.start + filmcraft_time::Tick((it.duration.0 as f64 * frac) as i64);
            app.session.execute("effects.addKeyframe", json!({"clip": clip_a.0, "effect": "motion", "param": "scale", "time": t.0})).unwrap();
        }
        app.session.execute("timeline.select", json!({"clips": [clip_a.0]})).unwrap();
        let (ei, times) = {
            let (_, it) = app.session.active_sequence().unwrap().find_item(clip_a).unwrap();
            let ei = it.effects.iter().position(|e| e.effect == "motion").unwrap();
            let times = it.effects[ei].params["scale"].keyframes.iter().map(|k| k.time).collect::<Vec<_>>();
            (ei, times)
        };
        let scale_keys = |app: &FilmcraftApp, clip: filmcraft_project::ClipId| {
            let (_, it) = app.session.active_sequence().unwrap().find_item(clip).unwrap();
            it.effects.iter().find(|e| e.effect == "motion").map(|e| e.params["scale"].keyframes.len()).unwrap_or(0)
        };
        app.ui.focused = crate::dock::PanelKind::EffectControls;
        app.ui.keyframe_selection =
            times.iter().map(|&t| crate::state::KeyframeRef { clip: clip_a.0, effect: ei, param: "scale".into(), mask: None, time: t }).collect();
        press(&mut app, &ctx, "edit.copy", FirePhase::Press);
        assert!(app.session.state.clipboard.is_empty(), "the engine clip clipboard stays empty");
        assert!(crate::menus::state_of(&app, "edit.paste").0, "Paste is enabled for the keyframe clipboard");
        assert!(crate::menus::state_of(&app, "edit.pasteInsert").0);

        // The panel now shows clip B: paste refuses instead of landing copies on A unseen.
        app.session.execute("timeline.select", json!({"clips": [clip_b.0]})).unwrap();
        app.session.execute("playhead.set", json!({"time": (it.end() - app.session.sequence_rate().frame_duration()).0})).unwrap();
        press(&mut app, &ctx, "edit.paste", FirePhase::Press);
        assert!(app.ui.status.contains("another clip"), "status: {}", app.ui.status);
        assert_eq!(scale_keys(&app, clip_a), 2, "nothing was pasted on A");
        assert_eq!(scale_keys(&app, clip_b), 0, "nothing was pasted on B");

        // Back on A: a key sits at the clip's first movable media time (so the placement clamp
        // floor is 0) and the playhead is before the clip (so the requested delta is negative):
        // the delta clamps to exactly zero, nothing is pasted, and the status says so instead
        // of silently doing nothing.
        app.session.execute("timeline.select", json!({"clips": [clip_a.0]})).unwrap();
        app.session.execute("playhead.set", json!({"time": (it.start - app.session.sequence_rate().frame_duration()).0})).unwrap();
        let ei = it.effects.iter().position(|e| e.effect == "motion").unwrap();
        // `time` is timeline time: a key at the clip's first frame is at the first movable
        // media time, which pins the placement clamp's floor to 0.
        app.session.execute("effects.addKeyframe", json!({"clip": clip_a.0, "effect": "motion", "param": "scale", "time": it.start.0})).unwrap();
        let keys_now: Vec<filmcraft_time::Tick> = {
            let (_, it) = app.session.active_sequence().unwrap().find_item(clip_a).unwrap();
            it.effects[ei].params["scale"].keyframes.iter().map(|k| k.time).collect()
        };
        let count = keys_now.len();
        app.ui.keyframe_selection =
            keys_now.iter().map(|&t| crate::state::KeyframeRef { clip: clip_a.0, effect: ei, param: "scale".into(), mask: None, time: t }).collect();
        press(&mut app, &ctx, "edit.copy", FirePhase::Press);
        app.ui.status = String::new();
        press(&mut app, &ctx, "edit.paste", FirePhase::Press);
        assert_eq!(app.ui.status, "Pasted keyframes would fall outside the clip");
        assert_eq!(scale_keys(&app, clip_a), count, "nothing was pasted");
    }

    /// A copied mask keyframe whose mask was removed (shifting another mask into its index)
    /// must not paste onto the replacement mask (#6443 review).
    #[test]
    fn keyframe_paste_refuses_when_the_copied_mask_was_removed() {
        let ctx = egui::Context::default();
        let mut app = demo_app();
        let clip = app.session.active_sequence().unwrap().video_tracks[0].items[0].id;
        let it = app.session.active_sequence().unwrap().video_tracks[0].items[0].clone();
        app.session.execute("timeline.select", json!({"clips": [clip.0]})).unwrap();
        app.session.execute("masks.add", json!({"clip": clip.0, "effect": "opacity", "shape": "ellipse"})).unwrap();
        app.session.execute("masks.add", json!({"clip": clip.0, "effect": "opacity", "shape": "ellipse"})).unwrap();
        let t = it.start + filmcraft_time::Tick((it.duration.0 as f64 * 0.5) as i64);
        app.session.execute("effects.addKeyframe", json!({"clip": clip.0, "effect": "opacity", "param": "feather", "mask": 0, "time": t.0})).unwrap();
        let ei = {
            let (_, it) = app.session.active_sequence().unwrap().find_item(clip).unwrap();
            it.effects.iter().position(|e| e.effect == "opacity").unwrap()
        };
        app.ui.focused = crate::dock::PanelKind::EffectControls;
        app.ui.keyframe_selection = vec![crate::state::KeyframeRef { clip: clip.0, effect: ei, param: "feather".into(), mask: Some(0), time: t }];
        press(&mut app, &ctx, "edit.copy", FirePhase::Press);
        assert_eq!(app.ui.keyframe_clipboard.len(), 1);

        // Removing the first mask shifts the second into index 0: the copied reference now
        // resolves to a different mask, so Paste must refuse, not copy onto it.
        app.session.execute("masks.remove", json!({"clip": clip.0, "effect": "opacity", "mask": 0})).unwrap();
        app.session.execute("playhead.set", json!({"time": (it.end() - app.session.sequence_rate().frame_duration()).0})).unwrap();
        app.ui.status = String::new();
        press(&mut app, &ctx, "edit.paste", FirePhase::Press);
        assert!(app.ui.status.contains("no longer exists"), "status: {}", app.ui.status);
        let (_, it) = app.session.active_sequence().unwrap().find_item(clip).unwrap();
        let opacity = it.effects.iter().find(|e| e.effect == "opacity").unwrap();
        assert_eq!(opacity.masks.len(), 1);
        assert!(opacity.masks[0].feather.keyframes.is_empty(), "nothing was pasted onto the replacement mask");
    }

    /// Menu/Copy-Paste invoked through `menus::invoke` (the menu, palette and automation
    /// route) act on the keyframes too, not only the Cmd+C/Cmd+V keyboard path (#6443).
    #[test]
    fn keyframe_copy_paste_via_menu_invoke() {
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
        app.ui.focused = crate::dock::PanelKind::EffectControls;
        app.ui.keyframe_selection =
            times.iter().map(|&t| crate::state::KeyframeRef { clip: clip.0, effect: ei, param: "scale".into(), mask: None, time: t }).collect();

        crate::menus::invoke(&mut app, &ctx, "edit.copy", json!({})).unwrap();
        assert_eq!(app.ui.keyframe_clipboard, app.ui.keyframe_selection);
        assert!(app.session.state.clipboard.is_empty(), "menu Copy did not copy the clip");

        let target = it.end() - app.session.sequence_rate().frame_duration();
        app.session.execute("playhead.set", json!({"time": target.0})).unwrap();
        crate::menus::invoke(&mut app, &ctx, "edit.paste", json!({})).unwrap();
        let (_, it) = app.session.active_sequence().unwrap().find_item(clip).unwrap();
        let e = it.effects.iter().find(|e| e.effect == "motion").unwrap();
        assert_eq!(e.params["scale"].keyframes.len(), 4, "menu Paste duplicated the keys");
        assert!(app.session.state.clipboard.is_empty(), "menu Paste did not paste a clip");
    }

    /// A clipboard copied in another document (epoch changed) is stale: Paste is
    /// disabled for it and refuses if invoked anyway (#6443 review).
    #[test]
    fn keyframe_paste_refuses_a_clipboard_from_another_document() {
        let ctx = egui::Context::default();
        let mut app = demo_app();
        let clip = app.session.active_sequence().unwrap().video_tracks[0].items[0].id;
        let it = app.session.active_sequence().unwrap().video_tracks[0].items[0].clone();
        let t = it.start + filmcraft_time::Tick((it.duration.0 as f64 * 0.5) as i64);
        app.session.execute("effects.addKeyframe", json!({"clip": clip.0, "effect": "motion", "param": "scale", "time": t.0})).unwrap();
        app.session.execute("timeline.select", json!({"clips": [clip.0]})).unwrap();
        let ei = {
            let (_, it) = app.session.active_sequence().unwrap().find_item(clip).unwrap();
            it.effects.iter().position(|e| e.effect == "motion").unwrap()
        };
        app.ui.focused = crate::dock::PanelKind::EffectControls;
        app.ui.keyframe_selection = vec![crate::state::KeyframeRef { clip: clip.0, effect: ei, param: "scale".into(), mask: None, time: t }];
        press(&mut app, &ctx, "edit.copy", FirePhase::Press);
        assert!(crate::menus::state_of(&app, "edit.paste").0, "Paste enabled in the copied document");

        app.session.document_epoch = app.session.document_epoch.wrapping_add(1);
        assert!(!crate::menus::state_of(&app, "edit.paste").0, "Paste disabled after the document changed");
        let err = crate::menus::paste_copied_keyframes(&mut app).unwrap_err();
        assert!(err.contains("another project"), "status: {err}");
    }

    /// With no clip, effect or mask selected, Effect Controls shows nothing: Paste is
    /// disabled and refuses instead of duplicating keys on an undisplayed clip
    /// (#6443 review).
    #[test]
    fn keyframe_paste_refuses_when_no_clip_is_displayed() {
        let ctx = egui::Context::default();
        let mut app = demo_app();
        let clip = app.session.active_sequence().unwrap().video_tracks[0].items[0].id;
        let it = app.session.active_sequence().unwrap().video_tracks[0].items[0].clone();
        let t = it.start + filmcraft_time::Tick((it.duration.0 as f64 * 0.5) as i64);
        app.session.execute("effects.addKeyframe", json!({"clip": clip.0, "effect": "motion", "param": "scale", "time": t.0})).unwrap();
        app.session.execute("timeline.select", json!({"clips": [clip.0]})).unwrap();
        let ei = {
            let (_, it) = app.session.active_sequence().unwrap().find_item(clip).unwrap();
            it.effects.iter().position(|e| e.effect == "motion").unwrap()
        };
        app.ui.focused = crate::dock::PanelKind::EffectControls;
        app.ui.keyframe_selection = vec![crate::state::KeyframeRef { clip: clip.0, effect: ei, param: "scale".into(), mask: None, time: t }];
        press(&mut app, &ctx, "edit.copy", FirePhase::Press);

        // Nothing displayed: no timeline selection, no effect, no mask.
        app.session.state.selection.clear();
        app.session.state.selected_effect = None;
        app.session.state.selected_mask = None;
        assert!(!crate::menus::state_of(&app, "edit.paste").0, "Paste is disabled with nothing displayed");
        let err = crate::menus::paste_copied_keyframes(&mut app).unwrap_err();
        assert!(err.contains("another clip"), "status: {err}");
        let (_, it) = app.session.active_sequence().unwrap().find_item(clip).unwrap();
        assert_eq!(it.effects[ei].params["scale"].keyframes.len(), 1, "nothing was pasted");
    }

    /// Structural change to the copied clip's effects since the copy (here: another
    /// effect applied) invalidates the clipboard fingerprint, so Paste refuses instead
    /// of resolving the copied indices against a changed effect stack (#6443 review).
    #[test]
    fn keyframe_paste_refuses_when_effects_changed_since_copy() {
        let ctx = egui::Context::default();
        let mut app = demo_app();
        let clip = app.session.active_sequence().unwrap().video_tracks[0].items[0].id;
        let it = app.session.active_sequence().unwrap().video_tracks[0].items[0].clone();
        let t = it.start + filmcraft_time::Tick((it.duration.0 as f64 * 0.5) as i64);
        app.session.execute("effects.addKeyframe", json!({"clip": clip.0, "effect": "motion", "param": "scale", "time": t.0})).unwrap();
        app.session.execute("timeline.select", json!({"clips": [clip.0]})).unwrap();
        let ei = {
            let (_, it) = app.session.active_sequence().unwrap().find_item(clip).unwrap();
            it.effects.iter().position(|e| e.effect == "motion").unwrap()
        };
        app.ui.focused = crate::dock::PanelKind::EffectControls;
        app.ui.keyframe_selection = vec![crate::state::KeyframeRef { clip: clip.0, effect: ei, param: "scale".into(), mask: None, time: t }];
        press(&mut app, &ctx, "edit.copy", FirePhase::Press);

        app.session.execute("effects.apply", json!({"effect": "invert"})).unwrap();
        let err = crate::menus::paste_copied_keyframes(&mut app).unwrap_err();
        assert!(err.contains("no longer exists"), "status: {err}");
        let (_, it) = app.session.active_sequence().unwrap().find_item(clip).unwrap();
        assert_eq!(it.effects[ei].params["scale"].keyframes.len(), 1, "nothing was pasted");
    }
}
