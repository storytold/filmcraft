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
        if std::thread::current().name().is_some_and(|n| n.ends_with("paste_image_event_writes_straight_alpha_rgba")) {
            thread_local!(static DIAG_PASTE: std::cell::Cell<u32> = const { std::cell::Cell::new(0) });
            if DIAG_PASTE.with(|n| n.replace(n.get() + 1)) < 8 {
                let left = ctx.input(|i| i.events.iter().map(|e| format!("{e:?}").chars().take(40).collect::<String>()).collect::<Vec<_>>());
                eprintln!(
                    "DIAG paste_image_event_writes_straight_alpha_rgba: logic pass fired {} focused {:?} text_focus {:?} events left {left:?}",
                    self.fired.len(),
                    self.ui.focused,
                    ctx.memory(|m| m.focused())
                );
            }
        }
        for fired in std::mem::take(&mut self.fired) {
            self.run_fired(ctx, fired);
        }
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
        if let Some(name) = std::thread::current().name().and_then(|n| n.rsplit("::").next()).filter(|n| {
            matches!(*n, "ctrl_plus_does_what_ctrl_equals_does_and_the_interface_zoom_can_be_reset" | "opening_a_clip_in_source_focuses_it_so_space_plays_it")
        }) {
            eprintln!("DIAG {name}: fired {id} focused {:?}", self.ui.focused);
        }
        if std::thread::current().name().is_some_and(|n| n.ends_with("paste_image_event_writes_straight_alpha_rgba")) {
            eprintln!("DIAG paste_image_event_writes_straight_alpha_rgba: run_fired {id} source={:?} phase={:?}", fired.source, fired.phase);
        }
        if std::thread::current().name().is_some_and(|n| n.ends_with("select_all_in_effect_controls_selects_its_keyframes_not_the_clips")) {
            eprintln!(
                "DIAG select_all_in_effect_controls_selects_its_keyframes_not_the_clips: fired {id} source {:?} phase {:?} focused {:?}",
                fired.source, fired.phase, self.ui.focused
            );
        }
        let pasted = fired.pasted.take();
        if id.starts_with("edit.paste") {
            for test in ["paste_image_event_writes_straight_alpha_rgba"] {
                eprintln!(
                    "DIAG {test}: fired {id} source={:?} phase={:?} focused={:?} pasted={}",
                    fired.source,
                    fired.phase,
                    self.ui.focused,
                    pasted.is_some()
                );
            }
        }
        let mut params = if fired.command.params.is_null() { json!({}) } else { fired.command.params.clone() };
        if fired.source == FireSource::Key && self.apply_key_rules(ctx, &id, fired.phase, &mut params) {
            return;
        }
        // q628 (recorded cross-owner edit, panels-w8): the Text panel toolbar's Extract and Lift clear the transcript
        // selection once they ran, as production's toolbar did; a shortcut, the palette and automation leave it.
        let from_toolbar = matches!(fired.source, FireSource::Pointer | FireSource::Access);
        match menus::invoke_with_paste(self, ctx, &id, params, pasted) {
            Ok(_) if from_toolbar && matches!(id.as_str(), "transcript.extract" | "transcript.lift") => self.ui.transcript_sel = None,
            Ok(_) => {}
            Err(e) => self.ui.status = e,
        }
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
            if std::thread::current().name().is_some_and(|n| n.ends_with("clear_in_effect_controls_removes_a_shown_transition")) {
                eprintln!(
                    "DIAG clear_in_effect_controls_removes_a_shown_transition: {id} shown {:?} transitions {:?} selected {:?} clips {:?} remove {remove:?}",
                    shown.iter().map(|(c, _, _)| *c).collect::<Vec<_>>(),
                    self.session.state.transition_selection,
                    crate::panels::transition_controls::selected(self),
                    self.session.state.selection
                );
            }
            if let Some((cmd, params)) = remove
                && let Err(e) = menus::invoke(self, ctx, cmd, params)
            {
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
        press(&mut app, &ctx, "playback.toggle", FirePhase::Repeat);
        assert_eq!(app.playback.playing, started, "repeats toggle nothing");

        let start = app.session.playhead();
        press(&mut app, &ctx, "playhead.stepForward", FirePhase::Press);
        let first = app.session.playhead();
        assert!(first > start, "the press steps");
        press(&mut app, &ctx, "playhead.stepForward", FirePhase::Repeat);
        assert!(app.session.playhead() > first, "a repeat steps again");
    }
}
