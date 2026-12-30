//! System-wide Capture shortcuts from the preferences (`capture.shortcuts`): registered through
//! the framework keymap's global-hotkey set, polled on the main thread each logic pass.

use serde_json::{Value, json};

use super::FilmcraftApp;
use filmcraft_engine::capture::CaptureShortcuts;

impl FilmcraftApp {
    pub(crate) fn poll_capture_hotkeys(&mut self, ctx: &egui::Context) {
        let desired = self.session.prefs.capture.shortcuts.clone();
        if self.capture_hotkeys_synced.as_ref() != Some(&desired) {
            self.sync_capture_hotkeys(ctx, &desired);
        }
        let events = match self.capture_hotkeys.as_mut() {
            Some(hotkeys) => hotkeys.poll(),
            None => return,
        };
        for event in events {
            if event.state != craft::keymap::global::KeyState::Pressed {
                continue;
            }
            let params = if event.command.params.is_null() { json!({}) } else { event.command.params.clone() };
            let (command, params) = self.capture_hotkey_command(&event.command.id, params);
            if let Err(e) = self.session.execute(command, params) {
                self.ui.status = e.to_string();
            }
        }
    }

    fn capture_hotkey_command(&self, id: &str, params: Value) -> (&'static str, Value) {
        match id {
            "capture.hotkey.start" => ("capture.start", json!({})),
            "capture.hotkey.pauseResume" => {
                let status = self.session.capture.status_value();
                match status["phase"].as_str().unwrap_or("idle") {
                    "paused" => ("capture.resume", json!({})),
                    "recording" => ("capture.pause", json!({})),
                    _ => ("capture.status", json!({})),
                }
            }
            "capture.hotkey.stop" => ("capture.stop", json!({})),
            "capture.hotkey.discard" => ("capture.stop", json!({"discard": true})),
            "capture.hotkey.nextScene" => ("capture.scene.activate", json!({"delta": 1})),
            "capture.hotkey.previousScene" => ("capture.scene.activate", json!({"delta": -1})),
            "capture.hotkey.marker" => ("capture.marker", json!({})),
            _ => ("capture.status", params),
        }
    }

    fn sync_capture_hotkeys(&mut self, ctx: &egui::Context, desired: &CaptureShortcuts) {
        let bindings = [
            ("capture.hotkey.start", &desired.start),
            ("capture.hotkey.pauseResume", &desired.pause_resume),
            ("capture.hotkey.stop", &desired.stop),
            ("capture.hotkey.discard", &desired.discard),
            ("capture.hotkey.nextScene", &desired.next_scene),
            ("capture.hotkey.previousScene", &desired.previous_scene),
            ("capture.hotkey.marker", &desired.marker),
        ];
        if bindings.iter().all(|(_, chord)| chord.is_empty()) {
            self.capture_hotkeys = None;
            self.capture_hotkeys_synced = Some(desired.clone());
            return;
        }
        let mut manager = match self.capture_hotkeys.take() {
            Some(h) => h,
            None => match craft::keymap::global::GlobalHotkeys::new() {
                Ok(h) => h,
                Err(e) => {
                    self.ui.status = format!("Capture shortcuts unavailable: {e}");
                    self.capture_hotkeys_synced = Some(desired.clone());
                    return;
                }
            },
        };
        manager.clear();
        let repaint = ctx.clone();
        manager.set_waker(move || repaint.request_repaint());
        let mut errors = Vec::new();
        for (id, text) in bindings {
            if text.is_empty() {
                continue;
            }
            match craft::keymap::Chord::parse(text) {
                Ok(chord) => {
                    if let Err(e) = manager.register(craft::keymap::CommandRef::new(id), chord) {
                        errors.push(format!("{text}: {e}"));
                    }
                }
                Err(e) => errors.push(format!("{text}: {e}")),
            }
        }
        if !errors.is_empty() {
            self.ui.status = format!("Capture shortcuts: {}", errors.join("; "));
        }
        self.capture_hotkeys = Some(manager);
        self.capture_hotkeys_synced = Some(desired.clone());
    }
}
